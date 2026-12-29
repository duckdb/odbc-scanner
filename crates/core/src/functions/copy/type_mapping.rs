//! The column types that `create_table` uses for DuckDB's types.

use std::collections::HashMap;

use duckdb_neo::{Error, Result, logical_type::LogicalTypeID, types::DecimalSignature};

use crate::dbms::Dbms;

const UNKNOWN_TYPE_NAME: &str = "DUCKDB_TYPE_UNKNOWN";

/// The names of types in the `column_types` option.
const TYPE_NAMES: &[(LogicalTypeID, &str)] = &[
    (LogicalTypeID::Invalid, "DUCKDB_TYPE_INVALID"),
    (LogicalTypeID::Boolean, "DUCKDB_TYPE_BOOLEAN"),
    (LogicalTypeID::TinyInt, "DUCKDB_TYPE_TINYINT"),
    (LogicalTypeID::SmallInt, "DUCKDB_TYPE_SMALLINT"),
    (LogicalTypeID::Integer, "DUCKDB_TYPE_INTEGER"),
    (LogicalTypeID::BigInt, "DUCKDB_TYPE_BIGINT"),
    (LogicalTypeID::UTinyInt, "DUCKDB_TYPE_UTINYINT"),
    (LogicalTypeID::USmallInt, "DUCKDB_TYPE_USMALLINT"),
    (LogicalTypeID::UInteger, "DUCKDB_TYPE_UINTEGER"),
    (LogicalTypeID::UBigInt, "DUCKDB_TYPE_UBIGINT"),
    (LogicalTypeID::Float, "DUCKDB_TYPE_FLOAT"),
    (LogicalTypeID::Double, "DUCKDB_TYPE_DOUBLE"),
    (LogicalTypeID::Timestamp, "DUCKDB_TYPE_TIMESTAMP"),
    (LogicalTypeID::Date, "DUCKDB_TYPE_DATE"),
    (LogicalTypeID::Time, "DUCKDB_TYPE_TIME"),
    (LogicalTypeID::Interval, "DUCKDB_TYPE_INTERVAL"),
    (LogicalTypeID::HugeInt, "DUCKDB_TYPE_HUGEINT"),
    (LogicalTypeID::UHugeInt, "DUCKDB_TYPE_UHUGEINT"),
    (LogicalTypeID::Varchar, "DUCKDB_TYPE_VARCHAR"),
    (LogicalTypeID::Blob, "DUCKDB_TYPE_BLOB"),
    (LogicalTypeID::Decimal, "DUCKDB_TYPE_DECIMAL"),
    (LogicalTypeID::TimestampSec, "DUCKDB_TYPE_TIMESTAMP_S"),
    (LogicalTypeID::TimestampMs, "DUCKDB_TYPE_TIMESTAMP_MS"),
    (LogicalTypeID::TimestampNs, "DUCKDB_TYPE_TIMESTAMP_NS"),
    (LogicalTypeID::Enum, "DUCKDB_TYPE_ENUM"),
    (LogicalTypeID::List, "DUCKDB_TYPE_LIST"),
    (LogicalTypeID::Struct, "DUCKDB_TYPE_STRUCT"),
    (LogicalTypeID::Map, "DUCKDB_TYPE_MAP"),
    (LogicalTypeID::Array, "DUCKDB_TYPE_ARRAY"),
    (LogicalTypeID::Uuid, "DUCKDB_TYPE_UUID"),
    (LogicalTypeID::Union, "DUCKDB_TYPE_UNION"),
    (LogicalTypeID::Bit, "DUCKDB_TYPE_BIT"),
    (LogicalTypeID::TimeTz, "DUCKDB_TYPE_TIME_TZ"),
    (LogicalTypeID::TimestampTz, "DUCKDB_TYPE_TIMESTAMP_TZ"),
    (LogicalTypeID::Any, "DUCKDB_TYPE_ANY"),
    (LogicalTypeID::BigNum, "DUCKDB_TYPE_BIGNUM"),
    (LogicalTypeID::SqlNull, "DUCKDB_TYPE_SQLNULL"),
];

/// The names of types in options and errors.
pub trait TypeName: Sized {
    fn from_type_name(name: &str) -> Result<Self>;

    fn type_name(self) -> &'static str;
}

impl TypeName for LogicalTypeID {
    fn from_type_name(name: &str) -> Result<Self> {
        let known = TYPE_NAMES.iter().find(|(_, known)| *known == name);
        known
            .map(|(id, _)| *id)
            .ok_or_else(|| Error::invalid_input(format!("Unknown DuckDB type name specified: '{name}'")))
    }

    fn type_name(self) -> &'static str {
        let known = TYPE_NAMES.iter().find(|(known, _)| *known == self);
        known.map_or(UNKNOWN_TYPE_NAME, |(_, name)| name)
    }
}

type Mapping = &'static [(LogicalTypeID, &'static str)];

// `{typmod1}` and `{typmod2}` stand for the precision and scale of a DECIMAL.

const ORACLE: Mapping = &[
    (LogicalTypeID::Boolean, "NUMBER(1,0)"),
    (LogicalTypeID::TinyInt, "NUMBER(3,0)"),
    (LogicalTypeID::UTinyInt, "NUMBER(3,0)"),
    (LogicalTypeID::SmallInt, "NUMBER(5,0)"),
    (LogicalTypeID::USmallInt, "NUMBER(5,0)"),
    (LogicalTypeID::Integer, "NUMBER(10,0)"),
    (LogicalTypeID::UInteger, "NUMBER(10,0)"),
    (LogicalTypeID::BigInt, "NUMBER(19,0)"),
    (LogicalTypeID::UBigInt, "NUMBER(19,0)"),
    (LogicalTypeID::Float, "BINARY_FLOAT"),
    (LogicalTypeID::Double, "BINARY_DOUBLE"),
    (LogicalTypeID::Decimal, "NUMBER({typmod1},{typmod2})"),
    (LogicalTypeID::Date, "DATE"),
    (LogicalTypeID::Timestamp, "TIMESTAMP(6)"),
    (LogicalTypeID::TimestampNs, "TIMESTAMP(9)"),
    (LogicalTypeID::Varchar, "NVARCHAR2(2000)"),
    (LogicalTypeID::Blob, "BLOB"),
];

const MSSQL: Mapping = &[
    (LogicalTypeID::Boolean, "BIT"),
    (LogicalTypeID::TinyInt, "SMALLINT"),
    (LogicalTypeID::UTinyInt, "SMALLINT"),
    (LogicalTypeID::SmallInt, "SMALLINT"),
    (LogicalTypeID::USmallInt, "INTEGER"),
    (LogicalTypeID::Integer, "INTEGER"),
    (LogicalTypeID::UInteger, "BIGINT"),
    (LogicalTypeID::BigInt, "BIGINT"),
    (LogicalTypeID::Float, "REAL"),
    (LogicalTypeID::Double, "FLOAT"),
    (LogicalTypeID::Decimal, "DECIMAL({typmod1},{typmod2})"),
    (LogicalTypeID::Date, "DATE"),
    (LogicalTypeID::Timestamp, "DATETIME2(6)"),
    (LogicalTypeID::TimestampNs, "DATETIME2(7)"),
    (LogicalTypeID::Varchar, "NVARCHAR(MAX)"),
    (LogicalTypeID::Blob, "VARBINARY(MAX)"),
];

const DB2: Mapping = &[
    (LogicalTypeID::Boolean, "BOOLEAN"),
    (LogicalTypeID::TinyInt, "SMALLINT"),
    (LogicalTypeID::UTinyInt, "SMALLINT"),
    (LogicalTypeID::SmallInt, "SMALLINT"),
    (LogicalTypeID::USmallInt, "INTEGER"),
    (LogicalTypeID::Integer, "INTEGER"),
    (LogicalTypeID::UInteger, "BIGINT"),
    (LogicalTypeID::BigInt, "BIGINT"),
    (LogicalTypeID::Float, "REAL"),
    (LogicalTypeID::Double, "DOUBLE"),
    (LogicalTypeID::Decimal, "DECIMAL({typmod1},{typmod2})"),
    (LogicalTypeID::Date, "DATE"),
    (LogicalTypeID::Timestamp, "TIMESTAMP(6)"),
    (LogicalTypeID::TimestampNs, "TIMESTAMP(9)"),
    (LogicalTypeID::Varchar, "VARCHAR(32672)"),
    (LogicalTypeID::Blob, "VARBINARY(32672)"),
];

const FIREBIRD: Mapping = &[
    (LogicalTypeID::Boolean, "BOOLEAN"),
    (LogicalTypeID::TinyInt, "SMALLINT"),
    (LogicalTypeID::UTinyInt, "SMALLINT"),
    (LogicalTypeID::SmallInt, "SMALLINT"),
    (LogicalTypeID::USmallInt, "INTEGER"),
    (LogicalTypeID::Integer, "INTEGER"),
    (LogicalTypeID::UInteger, "BIGINT"),
    (LogicalTypeID::BigInt, "BIGINT"),
    (LogicalTypeID::UBigInt, "INT128"),
    (LogicalTypeID::Float, "REAL"),
    (LogicalTypeID::Double, "DOUBLE PRECISION"),
    (LogicalTypeID::Decimal, "DECIMAL({typmod1},{typmod2})"),
    (LogicalTypeID::Date, "DATE"),
    (LogicalTypeID::Timestamp, "TIMESTAMP"),
    (LogicalTypeID::Varchar, "BLOB SUB_TYPE TEXT"),
    (LogicalTypeID::Blob, "BLOB"),
];

const GENERIC: Mapping = &[
    (LogicalTypeID::Boolean, "INTEGER"),
    (LogicalTypeID::TinyInt, "INTEGER"),
    (LogicalTypeID::UTinyInt, "INTEGER"),
    (LogicalTypeID::SmallInt, "INTEGER"),
    (LogicalTypeID::USmallInt, "INTEGER"),
    (LogicalTypeID::Integer, "INTEGER"),
    (LogicalTypeID::UInteger, "INTEGER"),
];

pub fn default_column_types(dbms: Dbms) -> HashMap<LogicalTypeID, String> {
    let mapping = match dbms {
        Dbms::Oracle => ORACLE,
        Dbms::Mssql => MSSQL,
        Dbms::Db2 => DB2,
        Dbms::Firebird => FIREBIRD,
        _ => GENERIC,
    };
    mapping.iter().map(|(id, name)| (*id, (*name).to_owned())).collect()
}

/// The column type for a type of DuckDB, with the precision and scale of a DECIMAL filled in.
pub fn column_type(
    mapping: &HashMap<LogicalTypeID, String>,
    id: LogicalTypeID,
    decimal: Option<DecimalSignature>,
) -> Result<String> {
    let column_type = mapping.get(&id).ok_or_else(|| {
        Error::invalid_input(format!(
            "'odbc_copy' error: column type not recognized, id: {}, name: '{}'",
            id as u32,
            id.type_name()
        ))
    })?;
    Ok(match decimal {
        Some(DecimalSignature { width, scale }) => column_type
            .replace("{typmod1}", &width.to_string())
            .replace("{typmod2}", &scale.to_string()),
        None => column_type.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_names_round_trip() {
        for (id, name) in TYPE_NAMES {
            assert_eq!(LogicalTypeID::from_type_name(name).unwrap(), *id);
            assert_eq!(id.type_name(), *name);
        }
        assert!(LogicalTypeID::from_type_name("INTEGER").is_err());
        assert_eq!(LogicalTypeID::Variant.type_name(), UNKNOWN_TYPE_NAME);
    }

    #[test]
    fn fills_in_precision_and_scale() {
        let mapping = default_column_types(Dbms::Oracle);
        let decimal = Some(DecimalSignature { width: 18, scale: 3 });
        assert_eq!(
            column_type(&mapping, LogicalTypeID::Decimal, decimal).unwrap(),
            "NUMBER(18,3)"
        );
        assert_eq!(column_type(&mapping, LogicalTypeID::Date, None).unwrap(), "DATE");
        assert_eq!(
            column_type(&mapping, LogicalTypeID::Uuid, None).unwrap_err().message,
            format!(
                "'odbc_copy' error: column type not recognized, id: {}, name: 'DUCKDB_TYPE_UUID'",
                LogicalTypeID::Uuid as u32
            )
        );
    }
}
