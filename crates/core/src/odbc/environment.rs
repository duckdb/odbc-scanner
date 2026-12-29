use std::ptr::null_mut;

use duckdb_neo::{Error, Result};
use odbc_defs::*;

use super::{Diagnostics, DriverManager};

/// An ODBC environment handle, set to ODBC 3 behaviour.
pub struct Environment {
    manager: &'static DriverManager,
    handle: SQLHENV,
}

// SAFETY: ODBC handles are not bound to a thread, and the driver manager serializes the calls on an environment.
unsafe impl Send for Environment {}

impl Environment {
    pub fn new() -> Result<Self> {
        let manager = DriverManager::get()?;
        let mut handle = null_mut();
        // SAFETY: `handle` receives the new environment.
        let ret = unsafe { manager.SQLAllocHandle(SQL_HANDLE_ENV, null_mut(), &mut handle) };
        if !SQL_SUCCEEDED(ret) {
            return Err(Error::invalid_input(format!(
                "'SQLAllocHandle' failed for ENV handle, return: {ret}"
            )));
        }

        let environment = Self { manager, handle };
        // SAFETY: the version is an integer attribute, passed in place of a pointer.
        let ret = unsafe {
            manager.SQLSetEnvAttr(
                handle,
                SQL_ATTR_ODBC_VERSION,
                SQL_OV_ODBC3 as usize as SQLPOINTER,
                0,
            )
        };
        if !SQL_SUCCEEDED(ret) {
            return Err(environment.error("'SQLSetEnvAttr' failed", ret));
        }
        Ok(environment)
    }

    pub fn manager(&self) -> &'static DriverManager {
        self.manager
    }

    pub fn raw(&self) -> SQLHENV {
        self.handle
    }

    /// An error for a call on this environment that returned `ret`.
    pub fn error(&self, what: &str, ret: SQLRETURN) -> Error {
        // SAFETY: the handle is live.
        let diagnostics = unsafe { Diagnostics::read(self.manager, SQL_HANDLE_ENV, self.handle) };
        Error::invalid_input(format!(
            "{what}, return: {ret}, diagnostics: '{diagnostics}'"
        ))
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        // SAFETY: the handle is live, and its connections were freed before.
        unsafe { self.manager.SQLFreeHandle(SQL_HANDLE_ENV, self.handle) };
    }
}
