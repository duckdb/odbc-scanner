use std::ptr::null_mut;

use duckdb_neo::{Error, Result};
use odbc_defs::{vendor::SQL_COPT_SS_ACCESS_TOKEN, *};

use super::ConnectionAttribute;
use crate::odbc::{Diagnostics, DriverManager, Environment, WideText};

const INFO_CAPACITY: usize = 256;

/// A connection handle, connected or not, and the environment it lives in.
pub struct ConnectionHandle {
    environment: Environment,
    raw: SQLHDBC,
}

// SAFETY: ODBC handles are not bound to a thread, and a connection is owned by one user at a time.
unsafe impl Send for ConnectionHandle {}
// SAFETY: through a shared reference only calls are made that ODBC allows on any thread.
unsafe impl Sync for ConnectionHandle {}

impl ConnectionHandle {
    pub fn new(environment: Environment) -> Result<Self> {
        let mut raw = null_mut();
        // SAFETY: the environment is live, and `raw` receives the new handle.
        let ret = unsafe {
            environment
                .manager()
                .SQLAllocHandle(SQL_HANDLE_DBC, environment.raw(), &mut raw)
        };
        if !SQL_SUCCEEDED(ret) {
            return Err(Error::invalid_input(format!(
                "'SQLAllocHandle' failed for DBC handle, return: {ret}"
            )));
        }
        Ok(Self { environment, raw })
    }

    pub fn manager(&self) -> &'static DriverManager {
        self.environment.manager()
    }

    pub fn raw(&self) -> SQLHDBC {
        self.raw
    }

    pub fn error(&self, what: impl std::fmt::Display, ret: SQLRETURN) -> Error {
        // SAFETY: the handle is live.
        unsafe { Diagnostics::read(self.manager(), SQL_HANDLE_DBC, self.raw) }.into_error(what, ret)
    }

    /// Passes a token for Microsoft Entra ID to the driver of SQL Server. Returns the buffer that holds it: driver
    /// managers keep the address and hand it to the driver when connecting.
    pub fn set_access_token(&self, token: &str, masked_url: &str) -> Result<Vec<u8>> {
        // The driver expects its ACCESSTOKEN struct: the size in bytes, followed by the token in UTF-16LE.
        let token = WideText::new(token);
        let mut buffer = (token.byte_len() as u32).to_ne_bytes().to_vec();
        buffer.extend(token.as_units().iter().flat_map(|unit| unit.to_ne_bytes()));

        // SAFETY: the buffer is not changed, and the caller keeps it until the connection is open.
        let ret = unsafe {
            self.manager().SQLSetConnectAttrW(
                self.raw,
                SQL_COPT_SS_ACCESS_TOKEN,
                buffer.as_mut_ptr().cast(),
                SQL_IS_POINTER,
            )
        };
        if !SQL_SUCCEEDED(ret) {
            let what =
                format!("'SQLSetConnectAttrW' failed for SQL_COPT_SS_ACCESS_TOKEN, connection string: '{masked_url}'");
            return Err(self.error(what, ret));
        }
        Ok(buffer)
    }

    pub fn set_attribute(&self, attribute: ConnectionAttribute, masked_url: &str) -> Result<()> {
        let ConnectionAttribute { key, value } = attribute;
        // SAFETY: integer attributes are passed in place of a pointer.
        let ret = unsafe {
            self.manager()
                .SQLSetConnectAttr(self.raw, key, value as isize as SQLPOINTER, 0)
        };
        if !SQL_SUCCEEDED(ret) {
            let what = format!(
                "'SQLSetConnectAttr' failed, attribute key: {key} value: {value}, connection string: '{masked_url}'"
            );
            return Err(self.error(what, ret));
        }
        Ok(())
    }

    pub fn connect(&self, url: &str, masked_url: &str) -> Result<()> {
        let mut url = WideText::new(url);
        let length = url.len() as SQLSMALLINT;
        // SAFETY: the connection string lives for the call, and no output is requested.
        let ret = unsafe {
            self.manager().SQLDriverConnectW(
                self.raw,
                null_mut(),
                url.as_mut_ptr(),
                length,
                null_mut(),
                0,
                null_mut(),
                SQL_DRIVER_NOPROMPT,
            )
        };
        if !SQL_SUCCEEDED(ret) {
            let what = format!("'SQLDriverConnect' failed, connection string: '{masked_url}'");
            return Err(self.error(what, ret));
        }
        Ok(())
    }

    pub fn info(&self, info: SQLUSMALLINT, info_name: &str, masked_url: &str) -> Result<String> {
        let mut text = [0u8; INFO_CAPACITY];
        let mut length = 0;
        // SAFETY: the buffer has the capacity passed along.
        let ret = unsafe {
            self.manager().SQLGetInfo(
                self.raw,
                info,
                text.as_mut_ptr().cast(),
                INFO_CAPACITY as SQLSMALLINT,
                &mut length,
            )
        };
        if !SQL_SUCCEEDED(ret) {
            let what = format!("'SQLGetInfo' failed for {info_name}, connection string: '{masked_url}'");
            return Err(self.error(what, ret));
        }

        let length = usize::try_from(length).unwrap_or(0).min(INFO_CAPACITY - 1);
        Ok(String::from_utf8_lossy(&text[..length]).into_owned())
    }
}

impl Drop for ConnectionHandle {
    fn drop(&mut self) {
        // SAFETY: the handle is live, and its statements were freed before. Disconnecting a handle that is not
        // connected fails without an effect, and so does rolling back.
        unsafe {
            if !SQL_SUCCEEDED(self.manager().SQLDisconnect(self.raw)) {
                // Some drivers, like the one of DB2, stay connected while a transaction is open
                self.manager().SQLEndTran(SQL_HANDLE_DBC, self.raw, SQL_ROLLBACK);
                self.manager().SQLDisconnect(self.raw);
            }
            self.manager().SQLFreeHandle(SQL_HANDLE_DBC, self.raw);
        }
    }
}
