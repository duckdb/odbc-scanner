//! The exported ODBC functions.
//!
//! # Safety
//!
//! All of them follow the ODBC contract: handles come from this driver, buffers have the lengths that go with them,
//! and bound buffers stay valid until they are unbound.

#![allow(
    clippy::missing_safety_doc,
    reason = "the module documentation states the common contract"
)]

use std::sync::{Arc, atomic::Ordering};

use odbc_defs::*;

use crate::{
    buffer::{read_text, write_optional, write_text},
    connection::{AttributeValue, Connection, Environment, Info},
    descriptor::Descriptor,
    handle::{Completion, Failure, OdbcHandle, Outcome, guard, lock, with_handle},
    names::SQL_COPT_SS_ACCESS_TOKEN,
    script::Diagnostic,
    statement::{BoundParameter, ColumnAttribute, Statement, Target},
};

/// Adds the warning for text that did not fit into the buffer.
fn with_truncation(completion: Completion, truncated: bool) -> Completion {
    match completion {
        Completion::Success(mut warnings) if truncated => {
            warnings.push(Diagnostic::new(
                "01004",
                "[Mock] String data, right truncated",
            ));
            Completion::Success(warnings)
        }
        other => other,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLAllocHandle(
    handle_type: SQLSMALLINT,
    input_handle: SQLHANDLE,
    output_handle: *mut SQLHANDLE,
) -> SQLRETURN {
    if output_handle.is_null() {
        return SQL_ERROR;
    }
    // SAFETY: the pointer is valid by the ODBC contract, as are the handles below.
    unsafe {
        output_handle.write(SQL_NULL_HANDLE);
        match handle_type {
            SQL_HANDLE_ENV => guard(|| {
                output_handle.write(Box::into_raw(Box::new(Environment::new())).cast());
                SQL_SUCCESS
            }),
            SQL_HANDLE_DBC => with_handle::<Environment>(input_handle, |_| {
                let connection = Arc::new(Connection::new());
                output_handle.write(Arc::into_raw(connection).cast_mut().cast());
                Ok(Completion::success())
            }),
            SQL_HANDLE_STMT => with_handle::<Connection>(input_handle, |connection| {
                let completion = connection.allocate_statement()?;
                let shared = input_handle.cast::<Connection>().cast_const();
                Arc::increment_strong_count(shared);
                let statement = Statement::new(Arc::from_raw(shared));
                output_handle.write(Box::into_raw(statement).cast());
                Ok(completion)
            }),
            _ => SQL_ERROR,
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLFreeHandle(
    handle_type: SQLSMALLINT,
    handle: SQLHANDLE,
) -> SQLRETURN {
    /// Checks the handle and invalidates it.
    unsafe fn retire<T: OdbcHandle>(handle: SQLHANDLE) -> Option<*mut T> {
        // SAFETY: the handle is valid by the ODBC contract.
        let object = unsafe { T::from_handle(handle) }?;
        object.tag().store(0, Ordering::Relaxed);
        Some(handle.cast())
    }
    // SAFETY: each pointer was made by `SQLAllocHandle` in the same way and is not used again.
    guard(|| unsafe {
        let freed = match handle_type {
            SQL_HANDLE_ENV => {
                retire::<Environment>(handle).map(|object| drop(Box::from_raw(object)))
            }
            SQL_HANDLE_DBC => {
                retire::<Connection>(handle).map(|object| drop(Arc::from_raw(object.cast_const())))
            }
            SQL_HANDLE_STMT => {
                retire::<Statement>(handle).map(|object| drop(Box::from_raw(object)))
            }
            _ => return SQL_ERROR,
        };
        freed.map_or(SQL_INVALID_HANDLE, |()| SQL_SUCCESS)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLSetEnvAttr(
    environment: SQLHENV,
    _attribute: SQLINTEGER,
    _value: SQLPOINTER,
    _length: SQLINTEGER,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe { with_handle::<Environment>(environment, |_| Ok(Completion::success())) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLDriverConnectW(
    connection: SQLHDBC,
    _window: SQLHWND,
    text: *mut SQLWCHAR,
    text_length: SQLSMALLINT,
    output: *mut SQLWCHAR,
    output_size: SQLSMALLINT,
    output_length: *mut SQLSMALLINT,
    _completion: SQLUSMALLINT,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe {
        with_handle::<Connection>(connection, |connection| {
            let text = read_text(text, text_length.into())?;
            let completion = connection.connect(&text)?;
            let size = output_size.saturating_mul(2);
            let (length, truncated) = write_text(&text, output.cast(), size)?;
            write_optional(output_length, length / 2);
            Ok(with_truncation(completion, truncated))
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLDisconnect(connection: SQLHDBC) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe { with_handle::<Connection>(connection, Connection::disconnect) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLEndTran(
    handle_type: SQLSMALLINT,
    handle: SQLHANDLE,
    completion_type: SQLSMALLINT,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe {
        match handle_type {
            SQL_HANDLE_DBC => with_handle::<Connection>(handle, |connection| {
                connection.end_transaction(completion_type)
            }),
            SQL_HANDLE_ENV => with_handle::<Environment>(handle, |_| Ok(Completion::success())),
            _ => SQL_ERROR,
        }
    }
}

/// Larger lengths mean that the pointer does not lead to a token.
const MAX_TOKEN_SIZE: u32 = 65_536;

/// Reads the length in bytes and the UTF-16 text of SQL Server's `ACCESSTOKEN` struct.
unsafe fn read_access_token(value: SQLPOINTER) -> Result<String, Diagnostic> {
    let null = || Diagnostic::new("HY009", "[Mock] Invalid use of null pointer");
    // SAFETY: the application passes a pointer to the struct.
    let size = unsafe { value.cast::<u32>().as_ref() }
        .copied()
        .ok_or_else(null)?;
    if size > MAX_TOKEN_SIZE {
        return Err(Diagnostic::new("HY024", "[Mock] Invalid attribute value"));
    }
    let units = SQLINTEGER::try_from(size / 2).unwrap_or(0);
    // SAFETY: the text follows the length.
    unsafe { read_text(value.byte_add(4).cast(), units) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLSetConnectAttrW(
    connection: SQLHDBC,
    attribute: SQLINTEGER,
    value: SQLPOINTER,
    _length: SQLINTEGER,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe {
        with_handle::<Connection>(connection, |connection| {
            let value = if attribute == SQL_COPT_SS_ACCESS_TOKEN {
                AttributeValue::AccessToken(read_access_token(value)?)
            } else {
                AttributeValue::Integer(value.addr())
            };
            connection.set_attribute(attribute, &value)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLGetConnectAttrW(
    connection: SQLHDBC,
    attribute: SQLINTEGER,
    value: SQLPOINTER,
    _size: SQLINTEGER,
    length: *mut SQLINTEGER,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe {
        with_handle::<Connection>(connection, |connection| {
            let (number, completion) = connection.attribute(attribute)?;
            write_optional(
                value.cast::<SQLUINTEGER>(),
                SQLUINTEGER::try_from(number).unwrap_or(0),
            );
            write_optional(length, 4);
            Ok(completion)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLGetInfoW(
    connection: SQLHDBC,
    info_type: SQLUSMALLINT,
    value: SQLPOINTER,
    size: SQLSMALLINT,
    length: *mut SQLSMALLINT,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe {
        with_handle::<Connection>(connection, |connection| {
            let (info, completion) = connection.info(info_type)?;
            let (written, truncated) = match info {
                Info::Text(text) => write_text(&text, value, size)?,
                Info::Short(number) => {
                    write_optional(value.cast(), number);
                    (2, false)
                }
                Info::Long(number) => {
                    write_optional(value.cast(), number);
                    (4, false)
                }
            };
            write_optional(length, written);
            Ok(with_truncation(completion, truncated))
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLPrepareW(
    statement: SQLHSTMT,
    text: *mut SQLWCHAR,
    length: SQLINTEGER,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe {
        with_handle::<Statement>(statement, |statement| {
            statement.prepare(&read_text(text, length)?)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLExecDirectW(
    statement: SQLHSTMT,
    text: *mut SQLWCHAR,
    length: SQLINTEGER,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe {
        with_handle::<Statement>(statement, |statement| {
            statement.execute_directly(&read_text(text, length)?)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLExecute(statement: SQLHSTMT) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe { with_handle::<Statement>(statement, Statement::execute) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLCancel(statement: SQLHSTMT) -> SQLRETURN {
    // SAFETY: see the module documentation.
    guard(|| match unsafe { Statement::from_handle(statement) } {
        Some(statement) => statement.cancel(),
        None => SQL_INVALID_HANDLE,
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLCancelHandle(
    handle_type: SQLSMALLINT,
    handle: SQLHANDLE,
) -> SQLRETURN {
    if handle_type == SQL_HANDLE_STMT {
        // SAFETY: see the module documentation.
        unsafe { SQLCancel(handle) }
    } else {
        SQL_ERROR
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLFreeStmt(statement: SQLHSTMT, option: SQLUSMALLINT) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe { with_handle::<Statement>(statement, |statement| statement.free(option)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLNumResultCols(
    statement: SQLHSTMT,
    count: *mut SQLSMALLINT,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe { with_output(statement, count, Statement::column_count) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLNumParams(
    statement: SQLHSTMT,
    count: *mut SQLSMALLINT,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe { with_output(statement, count, Statement::parameter_count) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLRowCount(statement: SQLHSTMT, count: *mut SQLLEN) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe { with_output(statement, count, Statement::row_count) }
}

/// Runs a function of the statement with a single output argument.
unsafe fn with_output<T>(
    statement: SQLHSTMT,
    output: *mut T,
    function: impl FnOnce(&Statement) -> Result<(T, Completion), Failure>,
) -> SQLRETURN {
    // SAFETY: the callers pass on the arguments they got.
    unsafe {
        with_handle::<Statement>(statement, |statement| {
            let (value, completion) = function(statement)?;
            write_optional(output, value);
            Ok(completion)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLColAttributeW(
    statement: SQLHSTMT,
    column: SQLUSMALLINT,
    field: SQLUSMALLINT,
    text: SQLPOINTER,
    size: SQLSMALLINT,
    length: *mut SQLSMALLINT,
    number: *mut SQLLEN,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe {
        with_handle::<Statement>(statement, |statement| {
            let (attribute, completion) = statement.column_attribute(column, field)?;
            match attribute {
                ColumnAttribute::Number(value) => {
                    write_optional(number, value);
                    Ok(completion)
                }
                ColumnAttribute::Text(value) => {
                    let (written, truncated) = write_text(&value, text, size)?;
                    write_optional(length, written);
                    Ok(with_truncation(completion, truncated))
                }
            }
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLDescribeParam(
    statement: SQLHSTMT,
    number: SQLUSMALLINT,
    sql_type: *mut SQLSMALLINT,
    size: *mut SQLULEN,
    decimal_digits: *mut SQLSMALLINT,
    nullable: *mut SQLSMALLINT,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe {
        with_handle::<Statement>(statement, |statement| {
            let (data_type, completion) = statement.describe_parameter(number)?;
            write_optional(sql_type, data_type.code);
            write_optional(size, SQLULEN::try_from(data_type.precision).unwrap_or(0));
            write_optional(
                decimal_digits,
                SQLSMALLINT::try_from(data_type.scale).unwrap_or(0),
            );
            write_optional(nullable, SQL_NULLABLE_UNKNOWN);
            Ok(completion)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLBindParameter(
    statement: SQLHSTMT,
    number: SQLUSMALLINT,
    direction: SQLSMALLINT,
    c_type: SQLSMALLINT,
    sql_type: SQLSMALLINT,
    column_size: SQLULEN,
    decimal_digits: SQLSMALLINT,
    pointer: SQLPOINTER,
    buffer_length: SQLLEN,
    indicator: *mut SQLLEN,
) -> SQLRETURN {
    let parameter = BoundParameter {
        c_type,
        sql_type,
        column_size,
        decimal_digits,
        target: Target {
            pointer,
            buffer_length,
            indicator,
        },
    };
    // SAFETY: see the module documentation.
    unsafe {
        with_handle::<Statement>(statement, |statement| {
            if direction != SQL_PARAM_INPUT {
                return Err(
                    Diagnostic::new("HYC00", "[Mock] Only input parameters are supported").into(),
                );
            }
            statement.bind_parameter(number, parameter)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLBindCol(
    statement: SQLHSTMT,
    number: SQLUSMALLINT,
    c_type: SQLSMALLINT,
    pointer: SQLPOINTER,
    buffer_length: SQLLEN,
    indicator: *mut SQLLEN,
) -> SQLRETURN {
    let target = Target {
        pointer,
        buffer_length,
        indicator,
    };
    // SAFETY: see the module documentation.
    unsafe {
        with_handle::<Statement>(statement, |statement| {
            statement.bind_column(number, c_type, target)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLFetch(statement: SQLHSTMT) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe { with_handle::<Statement>(statement, Statement::fetch) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLGetData(
    statement: SQLHSTMT,
    number: SQLUSMALLINT,
    c_type: SQLSMALLINT,
    pointer: SQLPOINTER,
    buffer_length: SQLLEN,
    indicator: *mut SQLLEN,
) -> SQLRETURN {
    let target = Target {
        pointer,
        buffer_length,
        indicator,
    };
    // SAFETY: see the module documentation.
    unsafe {
        with_handle::<Statement>(statement, |statement| {
            statement.get_data(number, c_type, target)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLGetStmtAttrW(
    statement: SQLHSTMT,
    attribute: SQLINTEGER,
    value: SQLPOINTER,
    _size: SQLINTEGER,
    length: *mut SQLINTEGER,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe {
        with_handle::<Statement>(statement, |statement| {
            let (number, completion) = statement.attribute(attribute)?;
            write_optional(value.cast::<SQLULEN>(), number);
            write_optional(length, SQL_IS_POINTER);
            Ok(completion)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLSetStmtAttrW(
    statement: SQLHSTMT,
    attribute: SQLINTEGER,
    value: SQLPOINTER,
    _length: SQLINTEGER,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe {
        with_handle::<Statement>(statement, |statement| {
            statement.set_attribute(attribute, value.addr())
        })
    }
}

unsafe fn set_descriptor_field(
    descriptor: SQLHDESC,
    record: SQLSMALLINT,
    field: SQLSMALLINT,
    value: SQLPOINTER,
) -> SQLRETURN {
    let set = |descriptor: &Descriptor| -> Outcome {
        let record = SQLUSMALLINT::try_from(record)
            .map_err(|_| Diagnostic::new("07009", "[Mock] Invalid descriptor index"))?;
        // The application passes a small number in the pointer, of which only these bits count.
        let value = value.addr() as u16;
        descriptor.set_field(record, field, value.cast_signed())
    };
    // SAFETY: the callers pass on the arguments they got.
    unsafe { with_handle::<Descriptor>(descriptor, set) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLSetDescField(
    descriptor: SQLHDESC,
    record: SQLSMALLINT,
    field: SQLSMALLINT,
    value: SQLPOINTER,
    _length: SQLINTEGER,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe { set_descriptor_field(descriptor, record, field, value) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLSetDescFieldW(
    descriptor: SQLHDESC,
    record: SQLSMALLINT,
    field: SQLSMALLINT,
    value: SQLPOINTER,
    _length: SQLINTEGER,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    unsafe { set_descriptor_field(descriptor, record, field, value) }
}

/// Finds a record of the last call, whose number starts at 1.
unsafe fn diagnostic(
    handle_type: SQLSMALLINT,
    handle: SQLHANDLE,
    record: SQLSMALLINT,
) -> Result<Diagnostic, SQLRETURN> {
    let record = usize::try_from(record)
        .ok()
        .and_then(|record| record.checked_sub(1));
    let index = record.ok_or(SQL_ERROR)?;
    // SAFETY: the callers pass on the handle they got.
    let diagnostics = unsafe {
        match handle_type {
            SQL_HANDLE_ENV => Environment::from_handle(handle).map(OdbcHandle::diagnostics),
            SQL_HANDLE_DBC => Connection::from_handle(handle).map(OdbcHandle::diagnostics),
            SQL_HANDLE_STMT => Statement::from_handle(handle).map(OdbcHandle::diagnostics),
            SQL_HANDLE_DESC => Descriptor::from_handle(handle).map(OdbcHandle::diagnostics),
            _ => return Err(SQL_ERROR),
        }
    };
    let diagnostics = lock(diagnostics.ok_or(SQL_INVALID_HANDLE)?);
    diagnostics.get(index).cloned().ok_or(SQL_NO_DATA)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLGetDiagRecW(
    handle_type: SQLSMALLINT,
    handle: SQLHANDLE,
    record: SQLSMALLINT,
    state: *mut SQLWCHAR,
    native_error: *mut SQLINTEGER,
    message: *mut SQLWCHAR,
    size: SQLSMALLINT,
    length: *mut SQLSMALLINT,
) -> SQLRETURN {
    const STATE_SIZE: SQLSMALLINT = 12;
    // SAFETY: see the module documentation.
    guard(|| unsafe {
        let diagnostic = match diagnostic(handle_type, handle, record) {
            Ok(diagnostic) => diagnostic,
            Err(code) => return code,
        };
        write_optional(native_error, diagnostic.native_error);
        let written = write_text(&diagnostic.state, state.cast(), STATE_SIZE)
            .and_then(|_| write_text(&diagnostic.message, message.cast(), size.saturating_mul(2)));
        finish_diagnostic(
            written.map(|(bytes, truncated)| (bytes / 2, truncated)),
            length,
        )
    })
}

/// The driver manager reads diagnostics itself only from drivers that have this function.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn SQLGetDiagFieldW(
    handle_type: SQLSMALLINT,
    handle: SQLHANDLE,
    record: SQLSMALLINT,
    field: SQLSMALLINT,
    value: SQLPOINTER,
    size: SQLSMALLINT,
    length: *mut SQLSMALLINT,
) -> SQLRETURN {
    // SAFETY: see the module documentation.
    guard(|| unsafe {
        let diagnostic = match diagnostic(handle_type, handle, record) {
            Ok(diagnostic) => diagnostic,
            Err(code) => return code,
        };
        let text = match field {
            SQL_DIAG_NATIVE => {
                write_optional(value.cast(), diagnostic.native_error);
                return SQL_SUCCESS;
            }
            SQL_DIAG_ROW_NUMBER => {
                write_optional(value.cast(), SQL_NO_ROW_NUMBER);
                return SQL_SUCCESS;
            }
            SQL_DIAG_COLUMN_NUMBER => {
                write_optional(value.cast(), SQL_NO_COLUMN_NUMBER);
                return SQL_SUCCESS;
            }
            SQL_DIAG_SQLSTATE => diagnostic.state,
            SQL_DIAG_MESSAGE_TEXT => diagnostic.message,
            SQL_DIAG_CLASS_ORIGIN | SQL_DIAG_SUBCLASS_ORIGIN => "ISO 9075".to_owned(),
            SQL_DIAG_CONNECTION_NAME | SQL_DIAG_SERVER_NAME => String::new(),
            _ => return SQL_ERROR,
        };
        finish_diagnostic(write_text(&text, value, size), length)
    })
}

unsafe fn finish_diagnostic(
    written: Result<(SQLSMALLINT, bool), Diagnostic>,
    length: *mut SQLSMALLINT,
) -> SQLRETURN {
    let Ok((written, truncated)) = written else {
        return SQL_ERROR;
    };
    // SAFETY: the callers pass on the pointer they got.
    unsafe { write_optional(length, written) };
    if truncated {
        SQL_SUCCESS_WITH_INFO
    } else {
        SQL_SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use std::{ptr::null_mut, thread, time::Duration};

    use super::*;

    /// The handles of one connection, freed in the right order.
    struct Session {
        environment: SQLHANDLE,
        connection: SQLHANDLE,
        statement: SQLHANDLE,
    }

    fn utf16(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    impl Session {
        fn new() -> Self {
            let mut session = Self {
                environment: null_mut(),
                connection: null_mut(),
                statement: null_mut(),
            };
            let mut text = utf16("DBMS=Test");
            // SAFETY: every handle is made from the one before it.
            unsafe {
                let code = SQLAllocHandle(SQL_HANDLE_ENV, null_mut(), &raw mut session.environment);
                assert_eq!(code, SQL_SUCCESS);
                let code = SQLAllocHandle(
                    SQL_HANDLE_DBC,
                    session.environment,
                    &raw mut session.connection,
                );
                assert_eq!(code, SQL_SUCCESS);
                let code = SQLDriverConnectW(
                    session.connection,
                    null_mut(),
                    text.as_mut_ptr(),
                    -3,
                    null_mut(),
                    0,
                    null_mut(),
                    0,
                );
                assert_eq!(code, SQL_SUCCESS);
                let code = SQLAllocHandle(
                    SQL_HANDLE_STMT,
                    session.connection,
                    &raw mut session.statement,
                );
                assert_eq!(code, SQL_SUCCESS);
            }
            session
        }

        fn prepare(&self, text: &str) -> SQLRETURN {
            let mut text = utf16(text);
            // SAFETY: the text has a terminator.
            unsafe { SQLPrepareW(self.statement, text.as_mut_ptr(), SQL_NTS) }
        }

        fn execute(&self, text: &str) -> SQLRETURN {
            assert_eq!(self.prepare(text), SQL_SUCCESS);
            // SAFETY: nothing is bound.
            unsafe { SQLExecute(self.statement) }
        }

        fn fetch(&self) -> SQLRETURN {
            // SAFETY: nothing is bound.
            unsafe { SQLFetch(self.statement) }
        }

        /// Reads the first column into a buffer of `size` bytes.
        fn read(&self, c_type: SQLSMALLINT, size: usize) -> (SQLRETURN, Vec<u8>, SQLLEN) {
            let mut buffer = vec![0xEE_u8; size];
            let mut indicator = 0;
            // SAFETY: the buffer has the given length.
            let code = unsafe {
                SQLGetData(
                    self.statement,
                    1,
                    c_type,
                    buffer.as_mut_ptr().cast(),
                    size.cast_signed(),
                    &raw mut indicator,
                )
            };
            (code, buffer, indicator)
        }

        fn state(&self) -> String {
            let mut state = [0_u16; 6];
            // SAFETY: the buffer has room for a state, the others are optional.
            unsafe {
                SQLGetDiagRecW(
                    SQL_HANDLE_STMT,
                    self.statement,
                    1,
                    state.as_mut_ptr(),
                    null_mut(),
                    null_mut(),
                    0,
                    null_mut(),
                );
            }
            String::from_utf16_lossy(&state[..5])
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            // SAFETY: the handles are not used afterwards.
            unsafe {
                SQLFreeHandle(SQL_HANDLE_STMT, self.statement);
                SQLDisconnect(self.connection);
                SQLFreeHandle(SQL_HANDLE_DBC, self.connection);
                SQLFreeHandle(SQL_HANDLE_ENV, self.environment);
            }
        }
    }

    #[test]
    fn text_is_read_in_parts() {
        let session = Session::new();
        assert_eq!(
            session.execute("COLUMNS a VARCHAR(9); ROW 'abcde'"),
            SQL_SUCCESS
        );
        assert_eq!(session.fetch(), SQL_SUCCESS);
        assert_eq!(
            session.read(SQL_C_CHAR, 4),
            (SQL_SUCCESS_WITH_INFO, b"abc\0".to_vec(), 5)
        );
        assert_eq!(session.state(), "01004");
        assert_eq!(
            session.read(SQL_C_CHAR, 4),
            (SQL_SUCCESS, b"de\0\xEE".to_vec(), 2)
        );
        assert_eq!(session.read(SQL_C_CHAR, 4).0, SQL_NO_DATA);
        assert_eq!(session.fetch(), SQL_NO_DATA);
    }

    #[test]
    fn parts_can_have_an_unknown_total_or_be_the_whole_value() {
        let session = Session::new();
        session.execute("COLUMNS a VARBINARY(9); ROW x'010203'; PARTS UNKNOWN");
        session.fetch();
        assert_eq!(
            session.read(SQL_C_BINARY, 2),
            (SQL_SUCCESS_WITH_INFO, vec![1, 2], SQL_NO_TOTAL)
        );
        assert_eq!(
            session.read(SQL_C_BINARY, 2),
            (SQL_SUCCESS, vec![3, 0xEE], 1)
        );

        let session = Session::new();
        session.execute("COLUMNS a VARBINARY(9); ROW x'010203'; PARTS SINGLE");
        session.fetch();
        assert_eq!(
            session.read(SQL_C_BINARY, 2),
            (SQL_SUCCESS_WITH_INFO, vec![1, 2], 3)
        );
        assert_eq!(
            session.read(SQL_C_BINARY, 3),
            (SQL_SUCCESS, vec![1, 2, 3], 3)
        );
    }

    #[test]
    fn bound_columns_are_filled_by_fetch() {
        let session = Session::new();
        session.execute("COLUMNS a INTEGER; ROW 7; ROW NULL");
        let (mut value, mut indicator) = (0_i32, 0);
        // SAFETY: both variables outlive the fetches below.
        unsafe {
            let code = SQLBindCol(
                session.statement,
                1,
                SQL_C_SLONG,
                (&raw mut value).cast(),
                4,
                &raw mut indicator,
            );
            assert_eq!(code, SQL_SUCCESS);
            assert_eq!(SQLFetch(session.statement), SQL_SUCCESS);
            assert_eq!((value, indicator), (7, 4));
            assert_eq!(SQLFetch(session.statement), SQL_SUCCESS);
            assert_eq!((value, indicator), (7, SQL_NULL_DATA));
        }
    }

    #[test]
    fn misuse_is_an_error() {
        let session = Session::new();
        // SAFETY: the driver checks the handles, and nothing is bound.
        unsafe {
            assert_eq!(SQLExecute(session.connection), SQL_INVALID_HANDLE);
            assert_eq!(SQLExecute(null_mut()), SQL_INVALID_HANDLE);
            assert_eq!(SQLExecute(session.statement), SQL_ERROR);
        }
        assert_eq!(session.state(), "HY010");
        assert_eq!(session.fetch(), SQL_ERROR);
        assert_eq!(session.state(), "24000");
        assert_eq!(session.prepare("SELECT 1"), SQL_ERROR);
        assert_eq!(session.state(), "42000");
        assert_eq!(session.execute("BINDINGS ?"), SQL_ERROR);
        assert_eq!(session.state(), "07002");
    }

    #[test]
    fn another_thread_cancels_a_slow_statement() {
        let session = Session::new();
        let address = session.statement.expose_provenance();
        thread::scope(|scope| {
            scope.spawn(move || {
                let statement = std::ptr::with_exposed_provenance_mut(address);
                loop {
                    thread::sleep(Duration::from_millis(5));
                    // SAFETY: the scope keeps the session alive.
                    if let Some(statement) = unsafe { Statement::from_handle(statement) }
                        && statement.interrupt()
                    {
                        break;
                    }
                }
            });
            assert_eq!(session.execute("COUNT 1; SLEEP 60000"), SQL_ERROR);
        });
        assert_eq!(session.state(), "HY008");
    }

    #[test]
    fn connections_do_not_share_state() {
        let (first, second) = (Session::new(), Session::new());
        assert_eq!(first.execute("DEFINE 'SELECT' AS COUNT 1"), SQL_SUCCESS);
        assert_eq!(first.prepare("SELECT 1"), SQL_SUCCESS);
        assert_eq!(second.prepare("SELECT 1"), SQL_ERROR);
        second.execute("JOURNAL");
        assert_eq!(second.fetch(), SQL_NO_DATA);
    }
}
