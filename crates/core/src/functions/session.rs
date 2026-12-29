//! `odbc_close`, the transaction functions and `odbc_cancel_query`: calls on an open connection.
//!
//! Each acts on the connection in the first row of a batch only and returns NULL for the other rows.

use duckdb_neo::{
    DuckDBType, Error, Result,
    connection::FunctionRegistrar,
    scalar::MicroScalar,
    signature::{FunctionDocumentationBuilder, SignatureBuilder},
    vector::Vector,
};
use odbc_defs::SQL_AUTOCOMMIT_OFF;

use super::{CATEGORY, first_row, with_side_effects};
use crate::{
    arguments::positional,
    connection::{Connection, Lease, TransactionEnd, cancel_running},
};

pub fn register<C: FunctionRegistrar>(link: &C) -> Result<()> {
    register_command(
        link,
        "odbc_close",
        "Closes an ODBC connection.",
        |argument| {
            let id = argument.ok_or_else(|| {
                Error::invalid_input(
                    "'odbc_close' error: specified ODBC connection argument must be not NULL",
                )
            })?;
            // Closing a connection twice is fine.
            if let Some(lease) = Lease::take(id) {
                lease.close();
            }
            Ok(())
        },
    )?;
    register_transaction_command(
        link,
        "odbc_begin_transaction",
        "Starts a transaction on an ODBC connection by turning autocommit off.",
        |connection| connection.set_autocommit(SQL_AUTOCOMMIT_OFF, "SQL_AUTOCOMMIT_OFF"),
    )?;
    register_transaction_command(
        link,
        "odbc_commit",
        "Commits the transaction of an ODBC connection.",
        |connection| connection.end_transaction(TransactionEnd::Commit),
    )?;
    register_transaction_command(
        link,
        "odbc_rollback",
        "Rolls back the transaction of an ODBC connection.",
        |connection| connection.end_transaction(TransactionEnd::Rollback),
    )?;
    register_cancel(link)
}

fn register_transaction_command<C: FunctionRegistrar>(
    link: &C,
    name: &'static str,
    description: &str,
    command: impl Fn(&Connection) -> Result<()> + Send + Sync + 'static,
) -> Result<()> {
    register_command(link, name, description, move |argument| {
        let id = argument.ok_or_else(|| null_connection(name))?;
        let lease = Lease::take(id).ok_or_else(|| {
            Error::invalid_input(format!(
                "'{name}' error: open ODBC connection not found, id: {id}"
            ))
        })?;
        command(lease.connection())
    })
}

/// Registers a function that takes a connection id, or `None` for NULL, and returns NULL.
fn register_command<C: FunctionRegistrar>(
    link: &C,
    name: &'static str,
    description: &str,
    command: impl Fn(Option<i64>) -> Result<()> + Send + Sync + 'static,
) -> Result<()> {
    let signature = signature(name, description).return_type(String::logical_type(link)?);
    let function = MicroScalar::with_signature(
        name,
        signature,
        move |_, arguments, mut output: Vector<'_, String>| {
            command(first_row(arguments, 0)?)?;
            output.writer()?.fill_null()
        },
    );
    with_side_effects(function).register(link)
}

fn register_cancel<C: FunctionRegistrar>(link: &C) -> Result<()> {
    const NAME: &str = "odbc_cancel_query";
    let signature = signature(
        NAME,
        "Cancels the query that runs on an ODBC connection. Returns whether there was one to cancel.",
    )
    .return_type(bool::logical_type(link)?);
    let function = MicroScalar::with_signature(
        NAME,
        signature,
        |_, arguments, mut output: Vector<'_, bool>| {
            let id = first_row(arguments, 0)?.ok_or_else(|| null_connection(NAME))?;
            let mut writer = output.writer()?;
            writer.fill_null()?;
            writer.set(0, &cancel_running(id))
        },
    );
    with_side_effects(function).register(link)
}

fn signature(name: &str, description: &str) -> SignatureBuilder {
    let documentation = FunctionDocumentationBuilder::new()
        .description(description)
        .add_example("", format!("{name}(getvariable('conn'))"))
        .add_category(CATEGORY);
    SignatureBuilder::new()
        .param(positional::<i64>("connection"))
        .documentation(documentation)
}

fn null_connection(function: &str) -> Error {
    Error::invalid_input(format!(
        "'{function}' error: specified ODBC connection must be not NULL"
    ))
}
