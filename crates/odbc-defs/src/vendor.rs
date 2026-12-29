//! Types, attributes and structs that the drivers of single systems add to ODBC.

use crate::sqltypes::*;

// SQL Server.

pub const SQL_SS_TIME2: SQLSMALLINT = -154;
pub const SQL_SS_TIMESTAMPOFFSET: SQLSMALLINT = -155;

/// The connection attribute for SQL Server's own isolation levels.
pub const SQL_COPT_SS_TXN_ISOLATION: SQLINTEGER = 1227;
/// The connection attribute that takes an access token before connecting.
pub const SQL_COPT_SS_ACCESS_TOKEN: SQLINTEGER = 1256;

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

// Snowflake.

pub const SQL_SF_TIMESTAMP_LTZ: SQLSMALLINT = 2000;
pub const SQL_SF_TIMESTAMP_TZ: SQLSMALLINT = 2001;
pub const SQL_SF_TIMESTAMP_NTZ: SQLSMALLINT = 2002;

// Db2.

pub const SQL_DB2_BLOB: SQLSMALLINT = -98;
pub const SQL_DB2_CLOB: SQLSMALLINT = -99;
pub const SQL_DB2_DBCLOB: SQLSMALLINT = -350;

const _: () = {
    assert!(size_of::<SQL_SS_TIME2_STRUCT>() == 12);
    assert!(size_of::<SQL_SS_TIMESTAMPOFFSET_STRUCT>() == 20);
};
