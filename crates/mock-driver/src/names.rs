//! Names of ODBC constants, for the command language and for what the driver reports back.

use odbc_defs::*;

/// Type codes of particular drivers.
pub const SQL_SS_TIME2: SQLSMALLINT = -154;
pub const SQL_SS_TIMESTAMPOFFSET: SQLSMALLINT = -155;
pub const SQL_SF_TIMESTAMP_LTZ: SQLSMALLINT = 2000;
pub const SQL_SF_TIMESTAMP_TZ: SQLSMALLINT = 2001;
pub const SQL_SF_TIMESTAMP_NTZ: SQLSMALLINT = 2002;
pub const SQL_DB2_BLOB: SQLSMALLINT = -98;
pub const SQL_DB2_CLOB: SQLSMALLINT = -99;
pub const SQL_DB2_DBCLOB: SQLSMALLINT = -350;

/// SQL Server's attribute that takes an access token before connecting.
pub const SQL_COPT_SS_ACCESS_TOKEN: SQLINTEGER = 1256;
/// SQL Server's attribute for its own isolation levels.
pub const SQL_COPT_SS_TXN_ISOLATION: SQLINTEGER = 1227;

type Names<T> = &'static [(&'static str, T)];

const SQL_TYPES: Names<SQLSMALLINT> = &[
    ("SQL_UNKNOWN_TYPE", SQL_UNKNOWN_TYPE),
    ("SQL_CHAR", SQL_CHAR),
    ("SQL_NUMERIC", SQL_NUMERIC),
    ("SQL_DECIMAL", SQL_DECIMAL),
    ("SQL_INTEGER", SQL_INTEGER),
    ("SQL_SMALLINT", SQL_SMALLINT),
    ("SQL_FLOAT", SQL_FLOAT),
    ("SQL_REAL", SQL_REAL),
    ("SQL_DOUBLE", SQL_DOUBLE),
    ("SQL_DATETIME", SQL_DATETIME),
    ("SQL_VARCHAR", SQL_VARCHAR),
    ("SQL_TYPE_DATE", SQL_TYPE_DATE),
    ("SQL_TYPE_TIME", SQL_TYPE_TIME),
    ("SQL_TYPE_TIMESTAMP", SQL_TYPE_TIMESTAMP),
    ("SQL_LONGVARCHAR", SQL_LONGVARCHAR),
    ("SQL_BINARY", SQL_BINARY),
    ("SQL_VARBINARY", SQL_VARBINARY),
    ("SQL_LONGVARBINARY", SQL_LONGVARBINARY),
    ("SQL_BIGINT", SQL_BIGINT),
    ("SQL_TINYINT", SQL_TINYINT),
    ("SQL_BIT", SQL_BIT),
    ("SQL_WCHAR", SQL_WCHAR),
    ("SQL_WVARCHAR", SQL_WVARCHAR),
    ("SQL_WLONGVARCHAR", SQL_WLONGVARCHAR),
    ("SQL_GUID", SQL_GUID),
    ("SQL_INTERVAL_YEAR_TO_MONTH", SQL_INTERVAL_YEAR_TO_MONTH),
    ("SQL_INTERVAL_DAY_TO_SECOND", SQL_INTERVAL_DAY_TO_SECOND),
    ("SQL_SS_TIME2", SQL_SS_TIME2),
    ("SQL_SS_TIMESTAMPOFFSET", SQL_SS_TIMESTAMPOFFSET),
    ("SQL_SF_TIMESTAMP_LTZ", SQL_SF_TIMESTAMP_LTZ),
    ("SQL_SF_TIMESTAMP_TZ", SQL_SF_TIMESTAMP_TZ),
    ("SQL_SF_TIMESTAMP_NTZ", SQL_SF_TIMESTAMP_NTZ),
    ("SQL_DB2_BLOB", SQL_DB2_BLOB),
    ("SQL_DB2_CLOB", SQL_DB2_CLOB),
    ("SQL_DB2_DBCLOB", SQL_DB2_DBCLOB),
];

const C_TYPES: Names<SQLSMALLINT> = &[
    ("SQL_C_CHAR", SQL_C_CHAR),
    ("SQL_C_WCHAR", SQL_C_WCHAR),
    ("SQL_C_BINARY", SQL_C_BINARY),
    ("SQL_C_BIT", SQL_C_BIT),
    ("SQL_C_TINYINT", SQL_C_TINYINT),
    ("SQL_C_STINYINT", SQL_C_STINYINT),
    ("SQL_C_UTINYINT", SQL_C_UTINYINT),
    ("SQL_C_SHORT", SQL_C_SHORT),
    ("SQL_C_SSHORT", SQL_C_SSHORT),
    ("SQL_C_USHORT", SQL_C_USHORT),
    ("SQL_C_LONG", SQL_C_LONG),
    ("SQL_C_SLONG", SQL_C_SLONG),
    ("SQL_C_ULONG", SQL_C_ULONG),
    ("SQL_C_SBIGINT", SQL_C_SBIGINT),
    ("SQL_C_UBIGINT", SQL_C_UBIGINT),
    ("SQL_C_FLOAT", SQL_C_FLOAT),
    ("SQL_C_DOUBLE", SQL_C_DOUBLE),
    ("SQL_C_NUMERIC", SQL_C_NUMERIC),
    ("SQL_C_TYPE_DATE", SQL_C_TYPE_DATE),
    ("SQL_C_TYPE_TIME", SQL_C_TYPE_TIME),
    ("SQL_C_TYPE_TIMESTAMP", SQL_C_TYPE_TIMESTAMP),
    ("SQL_C_GUID", SQL_C_GUID),
    ("SQL_C_DEFAULT", SQL_C_DEFAULT),
    ("SQL_ARD_TYPE", SQL_ARD_TYPE),
];

const CONNECTION_ATTRIBUTES: Names<SQLINTEGER> = &[
    ("SQL_ATTR_ACCESS_MODE", SQL_ATTR_ACCESS_MODE),
    ("SQL_ATTR_AUTOCOMMIT", SQL_ATTR_AUTOCOMMIT),
    ("SQL_ATTR_LOGIN_TIMEOUT", SQL_ATTR_LOGIN_TIMEOUT),
    ("SQL_ATTR_CONNECTION_TIMEOUT", SQL_ATTR_CONNECTION_TIMEOUT),
    ("SQL_ATTR_TXN_ISOLATION", SQL_ATTR_TXN_ISOLATION),
    ("SQL_ATTR_CURRENT_CATALOG", SQL_ATTR_CURRENT_CATALOG),
    ("SQL_ATTR_PACKET_SIZE", SQL_ATTR_PACKET_SIZE),
    ("SQL_COPT_SS_TXN_ISOLATION", SQL_COPT_SS_TXN_ISOLATION),
    ("SQL_COPT_SS_ACCESS_TOKEN", SQL_COPT_SS_ACCESS_TOKEN),
];

const DESCRIPTOR_FIELDS: Names<SQLSMALLINT> = &[
    ("SQL_DESC_COUNT", SQL_DESC_COUNT),
    ("SQL_DESC_TYPE", SQL_DESC_TYPE),
    ("SQL_DESC_CONCISE_TYPE", SQL_DESC_CONCISE_TYPE),
    ("SQL_DESC_PRECISION", SQL_DESC_PRECISION),
    ("SQL_DESC_SCALE", SQL_DESC_SCALE),
    ("SQL_DESC_UNSIGNED", SQL_DESC_UNSIGNED),
    ("SQL_DESC_TYPE_NAME", SQL_DESC_TYPE_NAME),
    ("SQL_DESC_NAME", SQL_DESC_NAME),
    ("SQL_DESC_LABEL", SQL_DESC_LABEL),
    ("SQL_DESC_DATA_PTR", SQL_DESC_DATA_PTR),
];

const FREE_STATEMENT_OPTIONS: Names<SQLUSMALLINT> = &[
    ("SQL_CLOSE", SQL_CLOSE),
    ("SQL_DROP", SQL_DROP),
    ("SQL_UNBIND", SQL_UNBIND),
    ("SQL_RESET_PARAMS", SQL_RESET_PARAMS),
];

const COMPLETIONS: Names<SQLSMALLINT> =
    &[("SQL_COMMIT", SQL_COMMIT), ("SQL_ROLLBACK", SQL_ROLLBACK)];

const INFO_TYPES: Names<SQLUSMALLINT> = &[
    ("SQL_DBMS_NAME", SQL_DBMS_NAME),
    ("SQL_DRIVER_NAME", SQL_DRIVER_NAME),
];

const HANDLE_TYPES: Names<SQLSMALLINT> = &[("SQL_HANDLE_STMT", SQL_HANDLE_STMT)];

const STATEMENT_ATTRIBUTES: Names<SQLINTEGER> = &[("SQL_ATTR_APP_ROW_DESC", SQL_ATTR_APP_ROW_DESC)];

fn name_of<T: Copy + PartialEq + ToString>(names: Names<T>, value: T) -> String {
    names
        .iter()
        .find(|(_, candidate)| *candidate == value)
        .map_or_else(|| value.to_string(), |(name, _)| (*name).to_owned())
}

fn value_of<T: Copy + Into<i64>>(names: Names<T>, name: &str) -> Option<i64> {
    names
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
        .map(|(_, value)| (*value).into())
}

/// The code of an SQL type, whose `SQL_` or `SQL_TYPE_` prefix is optional.
pub fn sql_type(name: &str) -> Option<SQLSMALLINT> {
    ["", "SQL_", "SQL_TYPE_"].iter().find_map(|prefix| {
        SQL_TYPES
            .iter()
            .find(|(candidate, _)| {
                candidate.len() == prefix.len() + name.len()
                    && candidate[..prefix.len()] == **prefix
                    && candidate[prefix.len()..].eq_ignore_ascii_case(name)
            })
            .map(|(_, code)| *code)
    })
}

pub fn sql_type_name(code: SQLSMALLINT) -> String {
    name_of(SQL_TYPES, code)
}

pub fn c_type_name(code: SQLSMALLINT) -> String {
    name_of(C_TYPES, code)
}

pub fn is_c_type(code: SQLSMALLINT) -> bool {
    C_TYPES.iter().any(|(_, candidate)| *candidate == code)
}

pub fn connection_attribute_name(attribute: SQLINTEGER) -> String {
    name_of(CONNECTION_ATTRIBUTES, attribute)
}

pub fn is_connection_attribute(attribute: SQLINTEGER) -> bool {
    CONNECTION_ATTRIBUTES
        .iter()
        .any(|(_, candidate)| *candidate == attribute)
}

pub fn descriptor_field_name(field: SQLSMALLINT) -> String {
    name_of(DESCRIPTOR_FIELDS, field)
}

pub fn free_statement_option_name(option: SQLUSMALLINT) -> String {
    name_of(FREE_STATEMENT_OPTIONS, option)
}

pub fn completion_name(completion: SQLSMALLINT) -> String {
    name_of(COMPLETIONS, completion)
}

/// The value of a constant that selects what an ODBC call works on.
pub fn argument_value(name: &str) -> Option<i64> {
    value_of(DESCRIPTOR_FIELDS, name)
        .or_else(|| value_of(CONNECTION_ATTRIBUTES, name))
        .or_else(|| value_of(FREE_STATEMENT_OPTIONS, name))
        .or_else(|| value_of(COMPLETIONS, name))
        .or_else(|| value_of(INFO_TYPES, name))
        .or_else(|| value_of(HANDLE_TYPES, name))
        .or_else(|| value_of(STATEMENT_ATTRIBUTES, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_types_resolve_with_and_without_prefix() {
        assert_eq!(sql_type("INTEGER"), Some(SQL_INTEGER));
        assert_eq!(sql_type("sql_integer"), Some(SQL_INTEGER));
        assert_eq!(sql_type("date"), Some(SQL_TYPE_DATE));
        assert_eq!(sql_type("TYPE_TIMESTAMP"), Some(SQL_TYPE_TIMESTAMP));
        assert_eq!(sql_type("SS_TIME2"), Some(-154));
        assert_eq!(sql_type("nothing"), None);
        assert_eq!(sql_type("é"), None);
    }

    #[test]
    fn unknown_codes_are_named_by_their_number() {
        assert_eq!(sql_type_name(-4711), "-4711");
        assert_eq!(c_type_name(SQL_C_SLONG), "SQL_C_SLONG");
    }
}
