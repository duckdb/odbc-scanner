use duckdb_neo::{Error, Result, logical_type::LogicalTypeID, value::Value};

use super::{Connection, Lease};
use crate::arguments::type_id;

/// The connection that the first argument of a table function names.
pub struct ConnectionArgument {
    pub lease: Lease,
    /// The connection was opened from a connection string, for this call only.
    pub one_off: bool,
}

impl ConnectionArgument {
    pub fn resolve(function: &str, argument: &Value) -> Result<Self> {
        if argument.is_null()? {
            return Err(null_connection(function));
        }
        match type_id(&argument.logical_type()?)? {
            LogicalTypeID::Varchar => {
                let url: String = argument.get()?.unwrap_or_default();
                Ok(Self {
                    lease: Lease::new(Connection::open(&url, "", &[])?),
                    one_off: true,
                })
            }
            LogicalTypeID::BigInt => {
                let id = argument.get()?.unwrap_or_default();
                let lease = Lease::take_for(function, "bind", id)?;
                Ok(Self { lease, one_off: false })
            }
            id => Err(Error::invalid_input(format!(
                "'{function}' error: invalid first argument specified, type ID: {}, must be either 'BIGINT' as an \
                 output of 'odbc_connect()' (example: 'FROM odbc_query(getvariable('conn'), ...)') or an ODBC \
                 connection string (for one-off queries)",
                id as u32
            ))),
        }
    }

    /// Whether to close the connection after the call, given the caller's `close_connection`.
    pub fn close_after(&self, function: &str, requested: Option<bool>) -> Result<bool> {
        match requested {
            Some(false) if self.one_off => Err(Error::invalid_input(format!(
                "'{function}' error: 'close_connection=FALSE' option cannot be specified along with a connection string"
            ))),
            Some(close) => Ok(close),
            None => Ok(self.one_off),
        }
    }
}

pub fn null_connection(function: &str) -> Error {
    Error::invalid_input(format!(
        "'{function}' error: specified ODBC connection must be not NULL"
    ))
}
