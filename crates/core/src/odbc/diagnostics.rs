use std::fmt;

use duckdb_neo::Error;
use odbc_defs::*;

use super::DriverManager;

const STATE_LENGTH: usize = 5;
const MESSAGE_CAPACITY: usize = 4096;

/// What the driver reports about the last call on a handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostics {
    /// The SQLSTATE of the last record.
    pub state: String,
    native_error: SQLINTEGER,
    /// The messages of all records.
    message: String,
}

impl Diagnostics {
    /// # Safety
    /// `handle` must be a live handle of `handle_type`.
    pub unsafe fn read(manager: &DriverManager, handle_type: SQLSMALLINT, handle: SQLHANDLE) -> Self {
        let mut diagnostics = Self {
            state: String::new(),
            native_error: -1,
            message: String::new(),
        };
        let mut state = [0; STATE_LENGTH + 1];
        let mut message = vec![0; MESSAGE_CAPACITY];

        for record in 1.. {
            let mut native_error = diagnostics.native_error;
            let mut length = 0;
            // SAFETY: the caller guarantees the handle, and the buffers have the capacities passed along.
            let ret = unsafe {
                manager.SQLGetDiagRecW(
                    handle_type,
                    handle,
                    record,
                    state.as_mut_ptr(),
                    &mut native_error,
                    message.as_mut_ptr(),
                    MESSAGE_CAPACITY as SQLSMALLINT,
                    &mut length,
                )
            };
            if !SQL_SUCCEEDED(ret) {
                break;
            }
            // A longer message was cut to the buffer, which ends with a NUL then.
            let length = usize::try_from(length).unwrap_or(0).min(MESSAGE_CAPACITY - 1);
            diagnostics.state = String::from_utf16_lossy(&state[..STATE_LENGTH]);
            diagnostics.native_error = native_error;
            diagnostics
                .message
                .push_str(&String::from_utf16_lossy(&message[..length]));
        }

        if diagnostics.state.is_empty() {
            return Self {
                state: "01000".to_owned(),
                native_error: 0,
                message: "N/A".to_owned(),
            };
        }
        diagnostics
    }

    /// The error for a call that returned `ret`.
    pub fn into_error(self, what: impl fmt::Display, ret: SQLRETURN) -> Error {
        Error::invalid_input(format!("{what}, return: {ret}, diagnostics: '{self}'"))
    }
}

impl fmt::Display for Diagnostics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}({}): {}", self.state, self.native_error, self.message)
    }
}
