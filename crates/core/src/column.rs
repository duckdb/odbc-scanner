//! The result columns of a statement and the DuckDB types they map to.

use std::{borrow::Cow, fmt};

use duckdb_neo::{
    DuckDBType, Error, Parameters, Result,
    connection::HasFactory,
    logical_type::{LogicalType, LogicalTypeID},
    types::DecimalSignature,
};
use odbc_defs::{
    vendor::{SQL_DB2_BLOB, SQL_DB2_CLOB, SQL_DB2_DBCLOB, SQL_SS_TIME2, SQL_SS_TIMESTAMPOFFSET},
    *,
};

use crate::{decimal::MAX_PRECISION, odbc::Statement, quirks::Quirks};

/// A result column as the driver describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub odbc_type: OdbcType,
}

/// The type of a column in ODBC's terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OdbcType {
    verbose_code: SQLLEN,
    /// The type code that tells dates, times and timestamps apart.
    code: SQLLEN,
    name: String,
    is_unsigned: bool,
    /// The DECIMAL the column maps to. Zero for other types.
    pub decimal: DecimalSignature,
    /// The precision the driver reports: zero when it is unlimited, and possibly beyond DuckDB's.
    source_precision: SQLLEN,
}

/// What a column is fetched as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnKind {
    Bool,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
    Decimal,
    Text,
    Blob,
    Uuid,
    Date,
    Time,
    TimeWithFraction,
    Timestamp,
    TimestampNs,
    TimestampWithOffset,
}

impl OdbcType {
    /// Whether the column can hold more digits than `SQL_NUMERIC_STRUCT`, so that only text keeps them all.
    pub fn exceeds_numeric_struct(&self) -> bool {
        self.source_precision > MAX_PRECISION.into()
    }

    fn kind(&self, quirks: &Quirks) -> Option<ColumnKind> {
        let by_sign = |signed, unsigned| if self.is_unsigned { unsigned } else { signed };
        Some(match SQLSMALLINT::try_from(self.code).ok()? {
            SQL_BIT => ColumnKind::Bool,
            SQL_TINYINT => by_sign(ColumnKind::I8, ColumnKind::U8),
            SQL_SMALLINT => by_sign(ColumnKind::I16, ColumnKind::U16),
            SQL_INTEGER => by_sign(ColumnKind::I32, ColumnKind::U32),
            SQL_BIGINT => by_sign(ColumnKind::I64, ColumnKind::U64),
            SQL_REAL => ColumnKind::F32,
            SQL_DOUBLE | SQL_FLOAT => ColumnKind::F64,
            SQL_DECIMAL | SQL_NUMERIC => ColumnKind::Decimal,
            SQL_CHAR | SQL_VARCHAR | SQL_LONGVARCHAR | SQL_WCHAR | SQL_WVARCHAR | SQL_WLONGVARCHAR => ColumnKind::Text,
            SQL_BINARY | SQL_VARBINARY | SQL_LONGVARBINARY => ColumnKind::Blob,
            SQL_GUID => ColumnKind::Uuid,
            SQL_TYPE_DATE => ColumnKind::Date,
            SQL_TYPE_TIME => ColumnKind::Time,
            SQL_SS_TIME2 => ColumnKind::TimeWithFraction,
            SQL_TYPE_TIMESTAMP if quirks.timestamp_columns_as_timestamp_ns => ColumnKind::TimestampNs,
            SQL_TYPE_TIMESTAMP => ColumnKind::Timestamp,
            SQL_SS_TIMESTAMPOFFSET => ColumnKind::TimestampWithOffset,
            _ => return None,
        })
    }

    /// Replaces type codes of single drivers by the standard ones.
    fn normalize(&mut self, quirks: &Quirks) {
        let code = match (SQLSMALLINT::try_from(self.code), self.name.as_str()) {
            (Ok(SQL_DB2_BLOB), "BLOB") => SQL_LONGVARBINARY,
            (Ok(SQL_DB2_CLOB), "CLOB") => SQL_LONGVARCHAR,
            (Ok(SQL_DB2_DBCLOB), "DBCLOB") => SQL_WLONGVARCHAR,
            (Ok(SQL_TYPE_TIMESTAMP), "DATE")
                if quirks.timestamp_columns_with_typename_date_as_date && self.verbose_code == SQL_DATE.into() =>
            {
                SQL_TYPE_DATE
            }
            _ => return,
        };
        self.verbose_code = code.into();
        self.code = code.into();
    }
}

impl fmt::Display for OdbcType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "code: {}, concise type: {}, type name: '{}', unsigned: {}, precision: {}, scale: {}, source precision: {}",
            self.verbose_code,
            self.code,
            self.name,
            u8::from(self.is_unsigned),
            self.decimal.width,
            self.decimal.scale,
            self.source_precision
        )
    }
}

impl Column {
    /// Describes the result columns of a prepared or executed statement.
    pub fn describe_all(statement: &Statement, query: &str) -> Result<Vec<Self>> {
        let count = statement
            .column_count()
            .map_err(|ret| statement.error(format!("'SQLNumResultCols' failed, query: '{query}'"), ret))?;
        let describer = Describer {
            statement,
            query,
            count,
        };
        (1..=count.max(0) as SQLUSMALLINT)
            .map(|index| describer.describe(index))
            .collect()
    }

    /// Settles what the column is fetched as.
    pub fn resolve(&mut self, quirks: &Quirks, query: &str) -> Result<ColumnKind> {
        self.odbc_type.normalize(quirks);
        self.odbc_type.kind(quirks).ok_or_else(|| {
            Error::invalid_input(format!(
                "Unsupported ODBC column type: {}, query: '{query}', column name: '{}'",
                self.odbc_type, self.name
            ))
        })
    }

    /// The name for the column at `index`, from 1. Columns without one are called `C0`, `C1` and so on: DuckDB does not
    /// accept two columns with an empty name.
    pub fn result_name(&self, index: SQLUSMALLINT) -> Cow<'_, str> {
        if self.name.is_empty() {
            return Cow::Owned(format!("C{}", index - 1));
        }
        Cow::Borrowed(&self.name)
    }

    pub fn logical_type<C: HasFactory>(&self, kind: ColumnKind, link: &C) -> Result<LogicalType> {
        let id = match kind {
            ColumnKind::Bool => LogicalTypeID::Boolean,
            ColumnKind::I8 => LogicalTypeID::TinyInt,
            ColumnKind::U8 => LogicalTypeID::UTinyInt,
            ColumnKind::I16 => LogicalTypeID::SmallInt,
            ColumnKind::U16 => LogicalTypeID::USmallInt,
            ColumnKind::I32 => LogicalTypeID::Integer,
            ColumnKind::U32 => LogicalTypeID::UInteger,
            ColumnKind::I64 => LogicalTypeID::BigInt,
            ColumnKind::U64 => LogicalTypeID::UBigInt,
            ColumnKind::F32 => LogicalTypeID::Float,
            ColumnKind::F64 => LogicalTypeID::Double,
            ColumnKind::Decimal => return self.odbc_type.decimal.logical_type(link),
            ColumnKind::Text => return String::logical_type(link),
            ColumnKind::Blob => LogicalTypeID::Blob,
            ColumnKind::Uuid => LogicalTypeID::Uuid,
            ColumnKind::Date => LogicalTypeID::Date,
            ColumnKind::Time | ColumnKind::TimeWithFraction => LogicalTypeID::Time,
            ColumnKind::Timestamp => LogicalTypeID::Timestamp,
            ColumnKind::TimestampNs => LogicalTypeID::TimestampNs,
            ColumnKind::TimestampWithOffset => LogicalTypeID::TimestampTz,
        };
        LogicalType::create_from_id(link, id, Parameters::None)
    }
}

struct Describer<'a> {
    statement: &'a Statement,
    query: &'a str,
    count: SQLSMALLINT,
}

impl Describer<'_> {
    fn describe(&self, index: SQLUSMALLINT) -> Result<Column> {
        let name = self.text(index, SQL_DESC_NAME, "SQL_DESC_NAME")?;
        let verbose_code = self.number(index, SQL_DESC_TYPE, "SQL_DESC_TYPE", -1)?;
        let code = self.number(index, SQL_DESC_CONCISE_TYPE, "SQL_DESC_CONCISE_TYPE", -1)?;
        let is_unsigned = self.number(index, SQL_DESC_UNSIGNED, "SQL_DESC_UNSIGNED", -1)? == SQL_TRUE.into();
        let type_name = self.text(index, SQL_DESC_TYPE_NAME, "SQL_DESC_TYPE_NAME")?;

        let mut odbc_type = OdbcType {
            verbose_code,
            code,
            name: type_name,
            is_unsigned,
            decimal: DecimalSignature { width: 0, scale: 0 },
            source_precision: 0,
        };
        if code == SQL_DECIMAL.into() || code == SQL_NUMERIC.into() {
            odbc_type.source_precision = self.number(index, SQL_DESC_PRECISION, "SQL_DESC_PRECISION", 0)?;
            let scale = self.number(index, SQL_DESC_SCALE, "SQL_DESC_SCALE", -1)?;
            odbc_type.decimal = self.decimal_signature(index, odbc_type.source_precision, scale)?;
        }
        Ok(Column { name, odbc_type })
    }

    /// The DECIMAL for a column. Unlimited and too large precisions become the widest one; every fetched value is
    /// checked to fit.
    fn decimal_signature(&self, index: SQLUSMALLINT, precision: SQLLEN, scale: SQLLEN) -> Result<DecimalSignature> {
        let width = match u8::try_from(precision) {
            Ok(width @ 1..=MAX_PRECISION) => width,
            _ => MAX_PRECISION,
        };
        if scale < 0 {
            return Err(Error::invalid_input(format!(
                "Decimal numbers with a negative scale cannot be represented as DuckDB's DECIMALs, scale: {scale}, \
                 column index: {index}, query: '{}'",
                self.query
            )));
        }
        Ok(DecimalSignature {
            width,
            scale: scale.min(width.into()) as u8,
        })
    }

    fn number(&self, index: SQLUSMALLINT, field: SQLSMALLINT, field_name: &str, default: SQLLEN) -> Result<SQLLEN> {
        self.statement
            .column_number(index, field, default)
            .map_err(|ret| self.error(index, field_name, ret))
    }

    fn text(&self, index: SQLUSMALLINT, field: SQLSMALLINT, field_name: &str) -> Result<String> {
        self.statement
            .column_text(index, field)
            .map_err(|ret| self.error(index, field_name, ret))
    }

    fn error(&self, index: SQLUSMALLINT, field_name: &str, ret: SQLRETURN) -> Error {
        let what = format!(
            "'SQLColAttribute' for {field_name} failed, column index: {index}, columns count: {}, query: '{}'",
            self.count, self.query
        );
        self.statement.error(what, ret)
    }
}

/// Checks that executing a statement did not change its columns. Their types can differ: the driver converts to the
/// types that preparing reported.
pub fn check_same(expected: &[Column], actual: &[Column], query: &str) -> Result<()> {
    if expected.len() != actual.len() {
        return Err(Error::invalid_input(format!(
            "Resulting columns from 'SQLPrepare' and 'SQLExecute' do not match, query: '{query}',  expected count: {}, \
             actual count: {}",
            expected.len(),
            actual.len()
        )));
    }

    let mut names = expected.iter().zip(actual).enumerate();
    match names.find(|(_, (expected, actual))| expected.name != actual.name) {
        Some((index, (expected, actual))) => Err(Error::invalid_input(format!(
            "Resulting columns from 'SQLPrepare' and 'SQLExecute' do not match, query: '{query}', index: {index}, \
             expected name: '{}', actual name: '{}'",
            expected.name, actual.name
        ))),
        None => Ok(()),
    }
}
