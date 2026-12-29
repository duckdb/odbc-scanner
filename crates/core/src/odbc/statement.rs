use std::{
    ptr::null_mut,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use duckdb_neo::{Error, Result};
use odbc_defs::*;

use super::{
    Diagnostics, DriverManager,
    vendor::{SQL_SS_TIME2_STRUCT, SQL_SS_TIMESTAMPOFFSET_STRUCT},
    wide::{WideText, narrow},
};

/// A C type the driver can fetch into.
///
/// # Safety
/// Every bit pattern must be a valid value.
pub unsafe trait FetchTarget: Copy + Default + Send + 'static {}

macro_rules! fetch_targets {
    ($($type:ty),+ $(,)?) => {
        // SAFETY: integers, floats and structs of integers have no invalid values.
        $(unsafe impl FetchTarget for $type {})+
    };
}

fetch_targets!(
    i8,
    u8,
    i16,
    u16,
    i32,
    u32,
    i64,
    u64,
    f32,
    f64,
    SQL_NUMERIC_STRUCT,
    SQLGUID,
    SQL_DATE_STRUCT,
    SQL_TIME_STRUCT,
    SQL_TIMESTAMP_STRUCT,
    SQL_SS_TIME2_STRUCT,
    SQL_SS_TIMESTAMPOFFSET_STRUCT,
);

/// Calls return this: the raw return code tells how a call failed.
type CallResult<T> = std::result::Result<T, SQLRETURN>;

const ATTRIBUTE_CAPACITY: usize = 1024;

/// A statement handle. Its connection frees it, since drivers do not expect a statement to be freed while another
/// thread uses the connection.
pub(crate) struct StatementHandle {
    manager: &'static DriverManager,
    /// Nobody will use the statement anymore.
    abandoned: AtomicBool,
    /// Null once freed. The lock keeps a cancellation from another thread off a handle that is being freed.
    handle: Mutex<SQLHSTMT>,
}

// SAFETY: ODBC handles are not bound to a thread, and the only call made concurrently is SQLCancelHandle, which ODBC
// allows while another thread uses the statement.
unsafe impl Send for StatementHandle {}
// SAFETY: as for `Send`.
unsafe impl Sync for StatementHandle {}

impl StatementHandle {
    fn raw(&self) -> SQLHSTMT {
        *self.handle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Asks the driver to stop the running call. Returns whether the driver accepted.
    pub(crate) fn cancel(&self) -> bool {
        let handle = self.handle.lock().unwrap_or_else(PoisonError::into_inner);
        if handle.is_null() {
            return false;
        }
        // SAFETY: the handle is live while the lock is held.
        SQL_SUCCEEDED(unsafe { self.manager.SQLCancelHandle(SQL_HANDLE_STMT, *handle) })
    }

    pub(crate) fn is_abandoned(&self) -> bool {
        self.abandoned.load(Ordering::Acquire)
    }

    /// To be called only while nothing else uses the connection.
    pub(crate) fn free(&self) {
        let mut handle = self.handle.lock().unwrap_or_else(PoisonError::into_inner);
        if handle.is_null() {
            return;
        }
        // SAFETY: the handle is live, and it is replaced by null so that nothing uses it afterwards.
        unsafe {
            self.manager.SQLFreeStmt(*handle, SQL_CLOSE);
            self.manager.SQLFreeHandle(SQL_HANDLE_STMT, *handle);
        }
        *handle = null_mut();
    }
}

/// An ODBC statement of a connection.
pub struct Statement(Arc<StatementHandle>);

/// How a parameter is bound, see `SQLBindParameter`.
pub struct ParameterBinding {
    pub c_type: SQLSMALLINT,
    pub sql_type: SQLSMALLINT,
    pub column_size: SQLULEN,
    pub digits: SQLSMALLINT,
    pub value: SQLPOINTER,
}

/// Where a column is fetched to, see `SQLBindCol`.
pub struct ColumnBinding {
    pub c_type: SQLSMALLINT,
    pub value: SQLPOINTER,
    pub length: usize,
    pub indicator: *mut SQLLEN,
}

/// What `SQLGetData` reported about the part it returned.
#[derive(Debug, Clone, Copy)]
pub struct DataPart {
    /// The driver has a warning, see [`Statement::diagnostics`].
    pub with_info: bool,
    /// The bytes that were available before this call, `SQL_NULL_DATA` or `SQL_NO_TOTAL`.
    pub length: SQLLEN,
}

impl Statement {
    /// # Safety
    /// `connection` must be a live, connected handle whose owner frees the statement, through [`Self::handle`], before
    /// it disconnects.
    pub(crate) unsafe fn allocate(manager: &'static DriverManager, connection: SQLHDBC) -> Result<Self> {
        let mut handle = null_mut();
        // SAFETY: the caller guarantees the connection; `handle` receives the new statement.
        let ret = unsafe { manager.SQLAllocHandle(SQL_HANDLE_STMT, connection, &mut handle) };
        if !SQL_SUCCEEDED(ret) {
            return Err(Error::invalid_input(format!(
                "'SQLAllocHandle' failed for STMT handle, return: {ret}"
            )));
        }
        Ok(Self(Arc::new(StatementHandle {
            manager,
            abandoned: AtomicBool::new(false),
            handle: Mutex::new(handle),
        })))
    }

    pub(crate) fn handle(&self) -> &Arc<StatementHandle> {
        &self.0
    }

    /// Lets the connection free the handle.
    pub(crate) fn abandon(&self) {
        self.0.abandoned.store(true, Ordering::Release);
    }

    pub fn diagnostics(&self) -> Diagnostics {
        // SAFETY: the driver manager rejects the null handle of a freed statement.
        unsafe { Diagnostics::read(self.0.manager, SQL_HANDLE_STMT, self.0.raw()) }
    }

    /// An error for a call on this statement that returned `ret`.
    pub fn error(&self, what: impl std::fmt::Display, ret: SQLRETURN) -> Error {
        Error::invalid_input(format!("{what}, return: {ret}, diagnostics: '{}'", self.diagnostics()))
    }

    // SAFETY of the calls below: a freed statement passes null, which the driver manager rejects with
    // SQL_INVALID_HANDLE, and out-pointers and buffers live for the call.

    pub fn prepare(&self, text: &str) -> CallResult<()> {
        let mut text = WideText::new(text);
        let length = text.len() as SQLINTEGER;
        // SAFETY: see above.
        check(unsafe { self.0.manager.SQLPrepareW(self.0.raw(), text.as_mut_ptr(), length) })
    }

    /// # Safety
    /// As for [`Self::execute`].
    pub unsafe fn execute_direct(&self, text: &str) -> CallResult<()> {
        let mut text = WideText::new(text);
        let length = text.len() as SQLINTEGER;
        // SAFETY: see above.
        check(unsafe { self.0.manager.SQLExecDirectW(self.0.raw(), text.as_mut_ptr(), length) })
    }

    /// Executes the prepared statement. A searched update that changes no row succeeds as well.
    ///
    /// # Safety
    /// Every buffer bound with [`Self::bind_parameter`] must be live and not be accessed during the call.
    pub unsafe fn execute(&self) -> CallResult<()> {
        // SAFETY: the caller guarantees the bound buffers.
        match unsafe { self.0.manager.SQLExecute(self.0.raw()) } {
            SQL_NO_DATA => Ok(()),
            ret => check(ret),
        }
    }

    /// Advances to the next row. Returns `false` after the last one.
    ///
    /// # Safety
    /// Every buffer bound with [`Self::bind_column`] must be live and not be accessed during the call.
    pub unsafe fn fetch(&self) -> CallResult<bool> {
        // SAFETY: the caller guarantees the bound buffers.
        match unsafe { self.0.manager.SQLFetch(self.0.raw()) } {
            SQL_NO_DATA => Ok(false),
            ret => check(ret).map(|()| true),
        }
    }

    /// Closes the cursor, if one is open.
    pub fn close_cursor(&self) -> CallResult<()> {
        // SAFETY: see above.
        check(unsafe { self.0.manager.SQLFreeStmt(self.0.raw(), SQL_CLOSE) })
    }

    pub fn reset_parameters(&self) -> CallResult<()> {
        // SAFETY: see above.
        check(unsafe { self.0.manager.SQLFreeStmt(self.0.raw(), SQL_RESET_PARAMS) })
    }

    pub fn parameter_count(&self) -> CallResult<SQLSMALLINT> {
        let mut count = -1;
        // SAFETY: see above.
        check(unsafe { self.0.manager.SQLNumParams(self.0.raw(), &mut count) }).map(|()| count)
    }

    /// The SQL type the driver expects for a parameter. Not every driver can tell.
    pub fn parameter_type(&self, parameter: SQLUSMALLINT) -> CallResult<SQLSMALLINT> {
        let (mut sql_type, mut size, mut digits, mut nullable) = (-1, 0, 0, 0);
        // SAFETY: see above.
        let ret = unsafe {
            self.0.manager.SQLDescribeParam(
                self.0.raw(),
                parameter,
                &mut sql_type,
                &mut size,
                &mut digits,
                &mut nullable,
            )
        };
        check(ret).map(|()| sql_type)
    }

    pub fn column_count(&self) -> CallResult<SQLSMALLINT> {
        let mut count = -1;
        // SAFETY: see above.
        check(unsafe { self.0.manager.SQLNumResultCols(self.0.raw(), &mut count) }).map(|()| count)
    }

    pub fn changed_rows(&self) -> CallResult<SQLLEN> {
        let mut count = -1;
        // SAFETY: see above.
        check(unsafe { self.0.manager.SQLRowCount(self.0.raw(), &mut count) }).map(|()| count)
    }

    /// Reads a numeric column attribute. `default` stays when the driver sets nothing.
    pub fn column_number(&self, column: SQLUSMALLINT, field: SQLSMALLINT, default: SQLLEN) -> CallResult<SQLLEN> {
        let mut number = default;
        // SAFETY: see above; the driver takes no text buffer.
        let ret = unsafe {
            self.0.manager.SQLColAttributeW(
                self.0.raw(),
                column,
                field as SQLUSMALLINT,
                null_mut(),
                0,
                null_mut(),
                &mut number,
            )
        };
        check(ret).map(|()| number)
    }

    pub fn column_text(&self, column: SQLUSMALLINT, field: SQLSMALLINT) -> CallResult<String> {
        let mut text = [0 as SQLWCHAR; ATTRIBUTE_CAPACITY];
        let mut byte_len = 0;
        // SAFETY: see above.
        let ret = unsafe {
            self.0.manager.SQLColAttributeW(
                self.0.raw(),
                column,
                field as SQLUSMALLINT,
                text.as_mut_ptr().cast(),
                size_of_val(&text) as SQLSMALLINT,
                &mut byte_len,
                null_mut(),
            )
        };
        check(ret)?;
        let length = usize::try_from(byte_len).unwrap_or(0) / size_of::<SQLWCHAR>();
        Ok(narrow(&text[..length.min(ATTRIBUTE_CAPACITY - 1)]))
    }

    /// Reads the next part of a column of the current row into `buffer`. Values that fit come in one part.
    ///
    /// # Safety
    /// A value of `c_type` must not be larger than a `T`: drivers ignore the size of the buffer for types of a fixed
    /// size.
    pub unsafe fn data<T: FetchTarget>(
        &self,
        column: SQLUSMALLINT,
        c_type: SQLSMALLINT,
        buffer: &mut [T],
    ) -> CallResult<DataPart> {
        let mut length = 0;
        // SAFETY: see above; `FetchTarget` lets the driver write any bytes into `buffer`.
        let ret = unsafe {
            self.0.manager.SQLGetData(
                self.0.raw(),
                column,
                c_type,
                buffer.as_mut_ptr().cast(),
                size_of_val(buffer) as SQLLEN,
                &mut length,
            )
        };
        check(ret).map(|()| DataPart {
            with_info: ret == SQL_SUCCESS_WITH_INFO,
            length,
        })
    }

    /// # Safety
    /// The value and the indicator must stay at their addresses for as long as [`Self::fetch`] is called, or until the
    /// column is bound again.
    pub unsafe fn bind_column(&self, column: SQLUSMALLINT, binding: ColumnBinding) -> CallResult<()> {
        // SAFETY: the caller guarantees the buffers.
        check(unsafe {
            self.0.manager.SQLBindCol(
                self.0.raw(),
                column,
                binding.c_type,
                binding.value,
                binding.length as SQLLEN,
                binding.indicator,
            )
        })
    }

    /// Binds an input parameter whose size is in `indicator`.
    ///
    /// # Safety
    /// `indicator` must be valid. It and the value must stay at their addresses for as long as [`Self::execute`] is
    /// called, or until the parameter is bound again or [`Self::reset_parameters`] is called.
    pub unsafe fn bind_parameter(
        &self,
        parameter: SQLUSMALLINT,
        binding: ParameterBinding,
        indicator: *mut SQLLEN,
    ) -> CallResult<()> {
        // SAFETY: the caller guarantees the buffers.
        check(unsafe {
            let length = if binding.value.is_null() { 0 } else { *indicator };
            self.0.manager.SQLBindParameter(
                self.0.raw(),
                parameter,
                SQL_PARAM_INPUT,
                binding.c_type,
                binding.sql_type,
                binding.column_size,
                binding.digits,
                binding.value,
                length,
                indicator,
            )
        })
    }

    /// The descriptor that says how columns are converted.
    pub fn row_descriptor(&self) -> CallResult<SQLHDESC> {
        let mut descriptor: SQLHDESC = null_mut();
        // SAFETY: see above; the attribute is a handle.
        let ret = unsafe {
            self.0.manager.SQLGetStmtAttr(
                self.0.raw(),
                SQL_ATTR_APP_ROW_DESC,
                (&raw mut descriptor).cast(),
                0,
                null_mut(),
            )
        };
        check(ret).map(|()| descriptor)
    }

    /// Sets an integer field of the descriptor returned by [`Self::row_descriptor`].
    ///
    /// # Safety
    /// `descriptor` must belong to this statement.
    pub unsafe fn set_descriptor_field(
        &self,
        descriptor: SQLHDESC,
        column: SQLUSMALLINT,
        field: SQLSMALLINT,
        value: SQLSMALLINT,
    ) -> CallResult<()> {
        // SAFETY: the caller guarantees the descriptor; integer fields are passed in place of a pointer.
        check(unsafe {
            self.0.manager.SQLSetDescField(
                descriptor,
                column as SQLSMALLINT,
                field,
                value as isize as SQLPOINTER,
                0,
            )
        })
    }
}

fn check(ret: SQLRETURN) -> CallResult<()> {
    if SQL_SUCCEEDED(ret) { Ok(()) } else { Err(ret) }
}
