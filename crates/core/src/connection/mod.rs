//! Connections to data sources, and who may use them when.

mod argument;
mod credentials;
mod handle;
mod lease;

use std::{
    ops::Deref,
    ptr::null_mut,
    sync::{Arc, Mutex},
};

use duckdb_neo::{Error, Result, connection::Context};
use odbc_defs::*;

pub use self::{
    argument::{ConnectionArgument, null_connection},
    lease::{Cancellable, Lease, ScanLease, cancel_running},
};
use self::{credentials::mask_credentials, handle::ConnectionHandle};
use crate::{
    dbms::Dbms,
    odbc::{Environment, Statement, StatementHandle},
    sync::lock,
};

/// An open connection to a data source.
pub struct Connection {
    handle: ConnectionHandle,
    dbms: Dbms,
    /// All statements that are not freed yet.
    statements: Mutex<Vec<Arc<StatementHandle>>>,
}

/// A statement of an open connection. When it is dropped while others use the connection, its handle is freed as soon
/// as they are done.
pub struct ConnectionStatement {
    statement: Statement,
    connection_id: i64,
}

impl Deref for ConnectionStatement {
    type Target = Statement;

    fn deref(&self) -> &Statement {
        &self.statement
    }
}

impl Drop for ConnectionStatement {
    fn drop(&mut self) {
        self.statement.abandon();
        Lease::clean_up(self.connection_id);
    }
}

/// An attribute to set before connecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionAttribute {
    pub key: SQLINTEGER,
    pub value: i64,
}

impl Connection {
    /// Connects with an ODBC connection string. An empty access token is not used.
    pub fn open(url: &str, access_token: &str, attributes: &[ConnectionAttribute]) -> Result<Self> {
        let handle = ConnectionHandle::new(Environment::new()?)?;
        let masked_url = mask_credentials(url);

        let token_buffer = (!access_token.is_empty())
            .then(|| handle.set_access_token(access_token, &masked_url))
            .transpose()?;
        for attribute in attributes {
            handle.set_attribute(*attribute, &masked_url)?;
        }
        handle.connect(url, &masked_url)?;
        drop(token_buffer);

        let dbms_name = handle.info(SQL_DBMS_NAME, "SQL_DBMS_NAME", &masked_url)?;
        let driver_name = handle.info(SQL_DRIVER_NAME, "SQL_DRIVER_NAME", &masked_url)?;
        Ok(Self {
            handle,
            dbms: Dbms::from_names(&dbms_name, &driver_name),
            statements: Mutex::default(),
        })
    }

    pub fn dbms(&self) -> Dbms {
        self.dbms
    }

    /// `id` is the one under which the connection is leased.
    fn statement(&self, id: i64) -> Result<ConnectionStatement> {
        // SAFETY: the handle is connected, and dropping the connection frees its statements first.
        let statement = unsafe { Statement::allocate(self.handle.manager(), self.handle.raw())? };
        lock(&self.statements).push(Arc::clone(statement.handle()));
        Ok(ConnectionStatement {
            statement,
            connection_id: id,
        })
    }

    fn has_abandoned(&self) -> bool {
        lock(&self.statements).iter().any(|statement| statement.is_abandoned())
    }

    /// Frees the statements that were dropped.
    fn free_abandoned(&self) {
        lock(&self.statements).retain(|statement| {
            let keep = !statement.is_abandoned();
            if !keep {
                statement.free();
            }
            keep
        });
    }

    pub fn autocommit(&self) -> Result<SQLUINTEGER> {
        let mut mode: SQLUINTEGER = 0;
        // SAFETY: the attribute is a 32-bit integer.
        let ret = unsafe {
            self.handle.manager().SQLGetConnectAttr(
                self.handle.raw(),
                SQL_ATTR_AUTOCOMMIT,
                (&raw mut mode).cast(),
                size_of_val(&mode) as SQLINTEGER,
                null_mut(),
            )
        };
        if !SQL_SUCCEEDED(ret) {
            return Err(self
                .handle
                .error("'SQLGetConnectAttr' failed for SQL_ATTR_AUTOCOMMIT", ret));
        }
        Ok(mode)
    }

    /// Sets the autocommit mode. `value_name` names the attribute or value in the error.
    pub fn set_autocommit(&self, mode: SQLUINTEGER, value_name: &str) -> Result<()> {
        // SAFETY: integer attributes are passed in place of a pointer.
        let ret = unsafe {
            self.handle.manager().SQLSetConnectAttr(
                self.handle.raw(),
                SQL_ATTR_AUTOCOMMIT,
                mode as usize as SQLPOINTER,
                0,
            )
        };
        if !SQL_SUCCEEDED(ret) {
            return Err(self
                .handle
                .error(format!("'SQLSetConnectAttr' failed for {value_name}"), ret));
        }
        Ok(())
    }

    pub fn end_transaction(&self, end: TransactionEnd) -> Result<()> {
        let (completion, name) = match end {
            TransactionEnd::Commit => (SQL_COMMIT, "SQL_COMMIT"),
            TransactionEnd::Rollback => (SQL_ROLLBACK, "SQL_ROLLBACK"),
        };
        // SAFETY: the handle is live.
        let ret = unsafe {
            self.handle
                .manager()
                .SQLEndTran(SQL_HANDLE_DBC, self.handle.raw(), completion)
        };
        if !SQL_SUCCEEDED(ret) {
            return Err(self.handle.error(format!("'SQLEndTran' failed for {name}"), ret));
        }
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        for statement in lock(&self.statements).drain(..) {
            statement.free();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionEnd {
    Commit,
    Rollback,
}

/// Fails when `enable_external_access` is off: drivers reach files and hosts past DuckDB's file systems.
pub fn verify_external_access(context: &Context) -> Result<()> {
    let setting = context.config()?.try_get_value("enable_external_access")?;
    match setting.map(|(value, _)| value.get::<bool>()).transpose()?.flatten() {
        Some(false) => Err(Error::invalid_input(
            "ODBC connections cannot be opened when external access is disabled (enable_external_access)",
        )),
        _ => Ok(()),
    }
}
