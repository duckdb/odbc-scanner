//! Queries and loads data in other databases through their ODBC drivers.

use duckdb_neo::{Result, connection::FunctionRegistrar};

/// Registers every function of the extension.
pub fn register<C: FunctionRegistrar>(_link: &C) -> Result<()> {
    Ok(())
}
