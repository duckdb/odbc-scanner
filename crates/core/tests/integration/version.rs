use std::io::Write;

use duckdb_neo::Result;

use crate::common::{Scanner, require_dbms};

/// The versions are shown in the log of the tests, also when they pass.
fn print_version(sql: &str, columns: &[usize]) -> Result<()> {
    let scanner = Scanner::open()?;
    let rows = scanner.odbc_query(sql, "")?;
    for &column in columns {
        let version = rows.text(column, 0).expect("the version is not NULL");
        assert_ne!(version, "");
        let _ = writeln!(std::io::stderr(), "{version}");
    }
    Ok(())
}

#[test]
fn common() -> Result<()> {
    require_dbms!(DuckDb | PostgreSql | MySql | MariaDb | ClickHouse | Spark | FlightSql);
    print_version("SELECT version()", &[0])
}

#[test]
fn mssql() -> Result<()> {
    require_dbms!(Mssql);
    print_version("SELECT @@version", &[0])
}

#[test]
fn oracle() -> Result<()> {
    require_dbms!(Oracle);
    print_version("SELECT * FROM PRODUCT_COMPONENT_VERSION", &[0, 2])
}

#[test]
fn db2() -> Result<()> {
    require_dbms!(Db2);
    print_version("SELECT SERVICE_LEVEL FROM SYSIBMADM.ENV_INST_INFO", &[0])
}

#[test]
fn snowflake() -> Result<()> {
    require_dbms!(Snowflake);
    print_version("SELECT current_version()", &[0])
}

#[test]
fn firebird() -> Result<()> {
    require_dbms!(Firebird);
    print_version(
        "SELECT 'Firebird ' || rdb$get_context('SYSTEM', 'ENGINE_VERSION') as version FROM rdb$database",
        &[0],
    )
}

#[test]
fn informix() -> Result<()> {
    require_dbms!(Informix);
    print_version(
        "SELECT FIRST 1 dbinfo('version', 'full') FROM sysmaster:sysshmvals",
        &[0],
    )
}
