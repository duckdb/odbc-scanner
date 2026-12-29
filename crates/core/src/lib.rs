//! Queries other databases, and loads data into them, through their ODBC drivers.

mod arguments;
mod column;
mod connection;
mod dbms;
mod decimal;
mod fetch;
mod functions;
mod odbc;
mod param;
mod printf;
mod quirks;
mod sync;
mod temporal;
mod text;
mod uuid;

use duckdb_neo::{Result, connection::FunctionRegistrar};

/// Registers every function of the extension.
pub fn register<C: FunctionRegistrar>(link: &C) -> Result<()> {
    functions::connect::register(link)?;
    functions::session::register(link)?;
    functions::query::register(link)?;
    functions::copy::register(link)?;
    functions::list_drivers::register(link)?;
    functions::list_data_sources::register(link)
}
