use duckdb_neo::Result;

use crate::common::{open_instance, query};

#[test]
fn drivers() -> Result<()> {
    let (_instance, connection) = open_instance()?;
    let rows = query(&connection, "FROM odbc_list_drivers()")?;
    assert_eq!(rows.type_name(0), "VARCHAR");
    assert_eq!(rows.type_name(1), "MAP(VARCHAR, VARCHAR)");
    for row in 0..rows.len() {
        assert_ne!(rows.text(0, row).as_deref(), Some(""));
    }
    Ok(())
}

#[test]
fn data_sources() -> Result<()> {
    let (_instance, connection) = open_instance()?;
    let rows = query(&connection, "FROM odbc_list_data_sources()")?;
    for row in 0..rows.len() {
        let kind = rows.text(2, row);
        assert!(
            matches!(kind.as_deref(), Some("USER" | "SYSTEM")),
            "{kind:?}"
        );
    }
    Ok(())
}
