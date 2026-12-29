//! Runs the extension against the database in `ODBC_CONN_STRING`; without it, tests that need a database are skipped.
//!
//! The functions are registered in process, or loaded from the file in `ODBC_SCANNER_EXTENSION`.

mod basic;
mod cancel;
mod common;
mod concurrency;
mod copy;
mod dates;
mod decimal;
mod handles;
mod list_env;
mod long_strings;
mod params;
mod reexecution;
mod scalar_rows;
mod sql_files;
mod version;
