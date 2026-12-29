//! The buffers that an application binds.

use odbc_defs::*;

use crate::{
    buffer::{read_bytes, terminated_length, write_optional},
    script::Diagnostic,
    value::{Conversion, Value, default_c_type, fixed_size},
};

/// `SQL_NTS` as an indicator.
const TERMINATED: SQLLEN = SQL_NTS as SQLLEN;

/// A record of the application row descriptor.
#[derive(Debug, Clone, Copy, Default)]
pub struct BoundColumn {
    pub c_type: Option<SQLSMALLINT>,
    pub precision: Option<SQLSMALLINT>,
    pub scale: Option<SQLSMALLINT>,
    pub target: Option<Target>,
}

#[derive(Debug, Clone, Copy)]
pub struct Target {
    pub pointer: SQLPOINTER,
    pub buffer_length: SQLLEN,
    pub indicator: *mut SQLLEN,
}

#[derive(Debug, Clone, Copy)]
pub struct BoundParameter {
    pub c_type: SQLSMALLINT,
    pub sql_type: SQLSMALLINT,
    pub column_size: SQLULEN,
    pub decimal_digits: SQLSMALLINT,
    pub target: Target,
}

/// The value that was bound to a parameter at execution.
pub struct Argument {
    pub number: SQLUSMALLINT,
    pub parameter: BoundParameter,
    pub value: Value,
}

/// Writes the indicator of a value, which must exist for NULL.
///
/// # Safety
///
/// `target` must be null or valid for writes.
pub unsafe fn write_indicator(target: *mut SQLLEN, length: Option<SQLLEN>) -> Result<(), Diagnostic> {
    if length.is_none() && target.is_null() {
        return Err(Diagnostic::new(
            "22002",
            "[Mock] Indicator variable required but not supplied",
        ));
    }
    // SAFETY: the caller guarantees the pointer.
    unsafe { write_optional(target, length.unwrap_or(SQL_NULL_DATA)) };
    Ok(())
}

pub fn byte_length(length: usize) -> SQLLEN {
    SQLLEN::try_from(length).unwrap_or(SQLLEN::MAX)
}

impl BoundColumn {
    /// What to convert a value of this SQL type to.
    pub fn conversion(&self, c_type: SQLSMALLINT, sql_type: SQLSMALLINT) -> Conversion {
        let c_type = match c_type {
            SQL_ARD_TYPE => self.c_type.unwrap_or(SQL_C_DEFAULT),
            other => other,
        };
        let numeric = self.scale.and_then(|scale| {
            let precision = self.precision.unwrap_or(38);
            Some((u8::try_from(precision).ok()?, i8::try_from(scale).ok()?))
        });
        Conversion {
            c_type: if c_type == SQL_C_DEFAULT {
                default_c_type(sql_type)
            } else {
                c_type
            },
            sql_type,
            numeric,
        }
    }
}

impl BoundParameter {
    /// Reads the bound value.
    ///
    /// # Safety
    ///
    /// The buffer and the indicator must still be valid.
    pub unsafe fn read(&self) -> Result<Value, Diagnostic> {
        // SAFETY: the caller guarantees the indicator to be valid unless null.
        let indicator = unsafe { self.target.indicator.as_ref() }.copied();
        if indicator == Some(SQL_NULL_DATA) {
            return Ok(Value::Null);
        }

        let c_type = if self.c_type == SQL_C_DEFAULT {
            default_c_type(self.sql_type)
        } else {
            self.c_type
        };
        let null_pointer = self.target.pointer.is_null();
        let length = match (fixed_size(c_type), indicator) {
            (Some(size), _) => size,
            (None, Some(length)) if length >= 0 => length.unsigned_abs(),
            _ if null_pointer => 0,
            (None, None | Some(TERMINATED)) => {
                let unit = if c_type == SQL_C_WCHAR { 2 } else { 1 };
                // SAFETY: the application promises terminated text by `SQL_NTS` or without an indicator.
                unsafe { terminated_length(self.target.pointer, unit) }
            }
            (None, Some(_)) => {
                return Err(Diagnostic::new("HYC00", "[Mock] Data at execution is not supported"));
            }
        };
        if null_pointer && length > 0 {
            return Err(Diagnostic::null_pointer());
        }
        // SAFETY: the application promises this many bytes.
        let bytes = unsafe { read_bytes(self.target.pointer, length) };
        Value::decode(&bytes, c_type, self.sql_type).ok_or_else(Diagnostic::invalid_c_type)
    }
}
