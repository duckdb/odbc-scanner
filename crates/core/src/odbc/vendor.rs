//! Types, attributes and structs that drivers add to ODBC.

use odbc_defs::*;

pub const SQL_SS_TIME2: SQLSMALLINT = -154;
pub const SQL_SS_TIMESTAMPOFFSET: SQLSMALLINT = -155;
pub const SQL_COPT_SS_ACCESS_TOKEN: SQLINTEGER = 1256;

pub const SQL_SF_TIMESTAMP_NTZ: SQLSMALLINT = 2002;

pub const SQL_DB2_BLOB: SQLSMALLINT = -98;
pub const SQL_DB2_CLOB: SQLSMALLINT = -99;
pub const SQL_DB2_DBCLOB: SQLSMALLINT = -350;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SQL_SS_TIME2_STRUCT {
    pub hour: SQLUSMALLINT,
    pub minute: SQLUSMALLINT,
    pub second: SQLUSMALLINT,
    /// Nanoseconds.
    pub fraction: SQLUINTEGER,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SQL_SS_TIMESTAMPOFFSET_STRUCT {
    pub year: SQLSMALLINT,
    pub month: SQLUSMALLINT,
    pub day: SQLUSMALLINT,
    pub hour: SQLUSMALLINT,
    pub minute: SQLUSMALLINT,
    pub second: SQLUSMALLINT,
    /// Nanoseconds.
    pub fraction: SQLUINTEGER,
    pub timezone_hour: SQLSMALLINT,
    pub timezone_minute: SQLSMALLINT,
}

const _: () = {
    assert!(size_of::<SQL_SS_TIME2_STRUCT>() == 12);
    assert!(size_of::<SQL_SS_TIMESTAMPOFFSET_STRUCT>() == 20);
};
