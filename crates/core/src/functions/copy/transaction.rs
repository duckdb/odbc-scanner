use duckdb_neo::{Error, Result};
use odbc_defs::*;

use crate::connection::{Connection, TransactionEnd};

/// The transaction of a copy, unless the caller wants none.
#[derive(Clone, Copy)]
pub struct CopyTransaction {
    /// The mode to restore at the end, or `None` without a transaction.
    original_autocommit: Option<SQLUINTEGER>,
}

impl CopyTransaction {
    /// Turns autocommit off, if the copy shall be a transaction.
    pub fn begin(connection: &Connection, copy_in_transaction: bool) -> Result<Self> {
        let mut original_autocommit = None;
        if copy_in_transaction {
            original_autocommit = Some(connection.autocommit()?);
            connection.set_autocommit(SQL_AUTOCOMMIT_OFF, "SQL_ATTR_AUTOCOMMIT")?;
        }
        Ok(Self { original_autocommit })
    }

    /// Commits what was copied so far.
    pub fn commit_part(self, connection: &Connection) -> Result<()> {
        match self.original_autocommit {
            Some(_) => connection.end_transaction(TransactionEnd::Commit),
            None => Ok(()),
        }
    }

    pub fn commit(self, connection: &Connection) -> Result<()> {
        let Some(original_autocommit) = self.original_autocommit else {
            return Ok(());
        };
        connection.end_transaction(TransactionEnd::Commit)?;
        connection.set_autocommit(original_autocommit, "SQL_ATTR_AUTOCOMMIT")
    }

    /// Rolls back when a step of the copy failed. The error stays the one of that step.
    pub fn roll_back_on_error<T>(self, connection: &Connection, step: Result<T>) -> Result<T> {
        // Errors of the source instance lose their class: a fatal one must not end the instance of the caller.
        let error = match step {
            Ok(value) => return Ok(value),
            Err(error) => Error::invalid_input(error.message),
        };
        let Some(original_autocommit) = self.original_autocommit else {
            return Err(error);
        };

        let also = |step: &str, other: Error| {
            Error::invalid_input(format!("{} (also, {step} failed: {})", error.message, other.message))
        };
        connection
            .end_transaction(TransactionEnd::Rollback)
            .map_err(|other| also("Rollback", other))?;
        connection
            .set_autocommit(original_autocommit, "SQL_ATTR_AUTOCOMMIT")
            .map_err(|other| also("SetTransactionMode", other))?;
        Err(error)
    }
}
