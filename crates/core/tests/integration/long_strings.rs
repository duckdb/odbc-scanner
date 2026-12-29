use duckdb_neo::Result;

use crate::common::{Dbms, Scanner, execute, require_dbms};

/// The digits 0 to 9 repeated up to `length` characters.
fn digits(length: usize) -> String {
    ('0'..='9').cycle().take(length).collect()
}

/// Lengths around the sizes of buffers, from 1 to 16 KiB.
fn lengths() -> impl Iterator<Item = usize> {
    (10..=14).flat_map(|power| (1 << power) - 4..(1 << power) + 4)
}

#[test]
fn text_parameters() -> Result<()> {
    let dbms = require_dbms!(not FlightSql);
    let cast = match dbms {
        Dbms::DuckDb | Dbms::Snowflake => "CAST(? AS VARCHAR)",
        Dbms::Mssql => "CAST(? AS VARCHAR(max))",
        Dbms::PostgreSql => "CAST(? AS TEXT)",
        Dbms::MySql | Dbms::MariaDb => "CAST(? AS CHAR(20000))",
        Dbms::Spark => "CAST(? AS STRING)",
        Dbms::ClickHouse => "CAST(? AS Nullable(VARCHAR)) AS col1",
        Dbms::Oracle => "to_nclob(?) FROM dual",
        Dbms::Db2 => "CAST(? AS VARCHAR(20000)) FROM sysibm.sysdummy1",
        // The page size limits the length, so the characters have to be of a single byte
        Dbms::Firebird => "CAST(? AS VARCHAR(20000) CHARACTER SET NONE) FROM RDB$DATABASE",
        Dbms::Informix => "CAST(? AS LVARCHAR(32739))",
        Dbms::FlightSql => unreachable!("skipped above"),
    };
    let scanner = Scanner::open()?;
    let statement =
        scanner.prepare_odbc_query(&format!("SELECT {cast}"), ", params=row(?::VARCHAR)")?;
    for text in lengths().map(digits) {
        let rows = execute(&statement, &[&text])?;
        assert!(
            rows.text(0, 0).as_ref() == Some(&text),
            "length {}",
            text.len()
        );
    }
    Ok(())
}

#[test]
fn concatenated_text_parameters_in_oracle() -> Result<()> {
    require_dbms!(Oracle);
    let scanner = Scanner::open()?;
    let sql = format!(
        "SELECT {} FROM dual",
        ["to_nclob(CAST(? AS NVARCHAR2(2000)))"; 8].join(" || ")
    );
    let options = format!(", params=row({})", ["?::VARCHAR"; 8].join(", "));
    let statement = scanner.prepare_odbc_query(&sql, &options)?;
    for text in (1020..1028).chain([2000]).map(digits) {
        let rows = execute(
            &statement,
            &[&text; 8].map(|text| text as &dyn duckdb_neo::QueryParameter),
        )?;
        assert!(
            rows.text(0, 0) == Some(text.repeat(8)),
            "length {}",
            text.len()
        );
    }
    Ok(())
}

#[test]
fn text_columns_in_flight_sql() -> Result<()> {
    require_dbms!(FlightSql);
    let scanner = Scanner::open()?;
    for repetitions in 1020..1028 {
        let rows =
            scanner.odbc_query(&format!("SELECT repeat('0123456789', {repetitions})"), "")?;
        assert_eq!(
            rows.text(0, 0).map(|text| text.len()),
            Some(repetitions * 10)
        );
    }
    Ok(())
}

#[test]
fn binary_parameters() -> Result<()> {
    let dbms = require_dbms!(DuckDb | Mssql | Oracle | Snowflake);
    let cast = match dbms {
        Dbms::DuckDb => "CAST(? AS BLOB)",
        Dbms::Mssql => "CAST(? AS VARBINARY(max))",
        Dbms::Oracle => "to_blob(?) FROM dual",
        _ => "CAST(? AS VARBINARY)",
    };
    let scanner = Scanner::open()?;
    let statement =
        scanner.prepare_odbc_query(&format!("SELECT {cast}"), ", params=row(?::BLOB)")?;
    for text in lengths().map(digits) {
        let rows = execute(&statement, &[&text])?;
        assert!(
            rows.blob(0, 0) == Some(text.clone().into_bytes()),
            "length {}",
            text.len()
        );
    }
    Ok(())
}
