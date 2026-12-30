//! A DuckDB instance with the extension, an ODBC connection opened through it, and readers for results.

use std::{env, io::Write, path::PathBuf};

use duckdb_neo::{
    Parameters, QueryParameter, Result,
    connection::Connection,
    data_chunk::DataChunk,
    environment::{Environment, StorageLocation},
    error::Error,
    instance::{AttachBuilder, Instance, InstanceBuilder},
    query_result::QueryResult,
    schema::Schema,
    statement::PreparedStatement,
    types::{BlobValue, DateValue, DecimalValue, HugeDecimal, LongDecimal, ShortDecimal, WordDecimal},
    vector::ReadableNativeElement,
};

/// The database behind `ODBC_CONN_STRING`, recognized by the driver name in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dbms {
    ClickHouse,
    Db2,
    DuckDb,
    Firebird,
    FlightSql,
    Informix,
    MariaDb,
    Mssql,
    MySql,
    Oracle,
    PostgreSql,
    Snowflake,
    Spark,
}

const DRIVERS: [(&str, Dbms); 14] = [
    ("{ClickHouse Driver}", Dbms::ClickHouse),
    ("{DB2 Driver}", Dbms::Db2),
    ("{DuckDB Driver}", Dbms::DuckDb),
    ("{Firebird Driver}", Dbms::Firebird),
    ("{Firebird ODBC Driver}", Dbms::Firebird),
    ("{FlightSQL Driver}", Dbms::FlightSql),
    ("{Informix Driver}", Dbms::Informix),
    ("{MariaDB Driver}", Dbms::MariaDb),
    ("{MSSQL Driver}", Dbms::Mssql),
    ("{MySQL Driver}", Dbms::MySql),
    ("{Oracle Driver}", Dbms::Oracle),
    ("{PostgreSQL Driver}", Dbms::PostgreSql),
    ("{Snowflake Driver}", Dbms::Snowflake),
    ("{Spark Driver}", Dbms::Spark),
];

impl Dbms {
    /// Returns `None` without `ODBC_CONN_STRING`, and panics when its driver is unknown.
    pub fn configured() -> Option<Self> {
        let conn_string = env::var("ODBC_CONN_STRING").ok()?;
        let driver = DRIVERS.iter().find(|(driver, _)| conn_string.contains(driver));
        match driver {
            Some((_, dbms)) => Some(*dbms),
            None => panic!("ODBC_CONN_STRING names no known driver, known are: {DRIVERS:?}"),
        }
    }

    /// The directory in `test/sql` with the tests for this database.
    pub fn test_directory(self) -> &'static str {
        match self {
            Dbms::ClickHouse => "clickhouse",
            Dbms::Db2 => "db2",
            Dbms::DuckDb => "duckdb",
            Dbms::Firebird => "firebird",
            Dbms::FlightSql => "flightsql",
            Dbms::Informix => "informix",
            Dbms::MariaDb | Dbms::MySql => "mysql",
            Dbms::Mssql => "mssql",
            Dbms::Oracle => "oracle",
            Dbms::PostgreSql => "postgres",
            Dbms::Snowflake => "snowflake",
            Dbms::Spark => "spark",
        }
    }

    /// The part of a `SELECT` without a table that this database requires.
    fn dual_clause(self) -> &'static str {
        match self {
            Dbms::Oracle => " FROM dual",
            Dbms::Db2 => " FROM sysibm.sysdummy1",
            Dbms::Firebird => " FROM rdb$database",
            _ => "",
        }
    }

    fn cast(self, value: &str, type_name: &str, alias: &str) -> String {
        let type_name = match self {
            Dbms::ClickHouse => format!("Nullable({type_name})"),
            _ => type_name.to_owned(),
        };
        format!("CAST({value} AS {type_name}) {alias}")
    }

    /// `value` cast to a 64-bit integer, without a `FROM` clause.
    pub fn cast_bigint(self, value: &str, alias: &str) -> String {
        let type_name = match self {
            Dbms::MySql | Dbms::MariaDb => "SIGNED",
            Dbms::Oracle => "NUMBER(18)",
            _ => "BIGINT",
        };
        self.cast(value, type_name, alias)
    }

    /// `value` as it is, for example a quoted text.
    pub fn select(self, value: &str) -> String {
        format!("SELECT {value}{}", self.dual_clause())
    }

    pub fn select_bigint(self, value: &str, alias: &str) -> String {
        format!("SELECT {}{}", self.cast_bigint(value, alias), self.dual_clause())
    }

    /// `value` is a `?` or the text of a date.
    pub fn select_date(self, value: &str, alias: &str) -> String {
        let value = match (self, value) {
            (_, "?") => "?".to_owned(),
            (Dbms::Oracle, date) => format!("to_date('{date}', 'YYYY-MM-DD')"),
            (Dbms::Informix, date) => format!("('{date}'::DATETIME YEAR TO DAY)::DATE"),
            (_, date) => format!("'{date}'"),
        };
        format!("SELECT {}{}", self.cast(&value, "DATE", alias), self.dual_clause())
    }

    pub fn cast_decimal(self, value: &str, precision: u8, scale: u8, alias: &str) -> String {
        self.cast(value, &format!("DECIMAL({precision}, {scale})"), alias)
    }

    pub fn select_decimal(self, value: &str, precision: u8, scale: u8, alias: &str) -> String {
        format!(
            "SELECT {}{}",
            self.cast_decimal(value, precision, scale, alias),
            self.dual_clause()
        )
    }
}

/// Reports a skipped test; written directly to stderr, as `cargo test` hides the output of passed tests.
pub fn report_skipped(reason: &str) {
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("test");
    // A closed stderr is no reason to fail the test
    let _ = writeln!(std::io::stderr(), "skipped {name}: {reason}");
}

/// Yields the configured database, or reports the test as skipped and returns from it.
/// `require_dbms!(A | B)` runs only on these databases, `require_dbms!(not A | B)` on all others.
macro_rules! require_dbms {
    (@run $matches:expr) => {
        match $crate::common::Dbms::configured() {
            None => {
                $crate::common::report_skipped("ODBC_CONN_STRING is not set");
                return Ok(());
            }
            Some(dbms) if !$matches(dbms) => {
                $crate::common::report_skipped(&format!("does not apply to {dbms:?}"));
                return Ok(());
            }
            Some(dbms) => dbms,
        }
    };
    () => {
        require_dbms!(@run |_| true)
    };
    (not $($dbms:ident)|+) => {
        require_dbms!(@run |dbms| !matches!(dbms, $($crate::common::Dbms::$dbms)|+))
    };
    ($($dbms:ident)|+) => {
        require_dbms!(@run |dbms| matches!(dbms, $($crate::common::Dbms::$dbms)|+))
    };
}

pub(crate) use require_dbms;

/// Escapes text for the inside of a single quoted SQL literal.
pub fn quoted(text: &str) -> String {
    text.replace('\'', "''")
}

/// Opens an in-memory instance that has the functions of the extension.
pub fn open_instance() -> Result<(Instance, Connection)> {
    let extension = env::var("ODBC_SCANNER_EXTENSION").ok();
    // Otherwise a missing function silently loads the published extension
    let mut builder = InstanceBuilder::new()
        .option("threads", "1")
        .option("autoload_known_extensions", "false")
        .option("autoinstall_known_extensions", "false");
    if extension.is_some() {
        builder = builder.option("allow_unsigned_extensions", "true");
    }
    let instance = builder.build(Environment::new()?)?;
    instance.attach(AttachBuilder::new(StorageLocation::InMemory).make_default())?;
    let connection = instance.connect()?;
    match extension {
        Some(path) => {
            connection.execute(format!("LOAD '{}'", quoted(&path)), Parameters::None)?;
        }
        None => odbc_scanner_core::register(&connection)?,
    }
    Ok((instance, connection))
}

pub fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A DuckDB connection whose variable `conn` holds an open ODBC connection.
pub struct Scanner {
    pub connection: Connection,
    pub instance: Instance,
}

impl Scanner {
    pub fn open() -> Result<Self> {
        let (instance, connection) = open_instance()?;
        let scanner = Self { connection, instance };
        scanner.reconnect()?;
        Ok(scanner)
    }

    /// Sets the variable `conn` to a new ODBC connection.
    pub fn reconnect(&self) -> Result<()> {
        let conn_string = env::var("ODBC_CONN_STRING").expect("checked by require_dbms");
        let sql = format!("SET VARIABLE conn = odbc_connect('{}')", quoted(&conn_string));
        self.connection.execute(sql, Parameters::None).map(drop)
    }

    /// The handle that the variable `conn` holds.
    pub fn handle(&self) -> Result<i64> {
        let rows = self.query("SELECT getvariable('conn')")?;
        Ok(rows.i64(0, 0).expect("the variable is set"))
    }

    pub fn query(&self, sql: &str) -> Result<Rows> {
        query(&self.connection, sql)
    }

    /// The text of a call of `odbc_query` on the connection, `options` start with a comma.
    pub fn odbc_query_sql(remote_sql: &str, options: &str) -> String {
        format!(
            "FROM odbc_query(getvariable('conn'), '{}'{options})",
            quoted(remote_sql)
        )
    }

    /// Runs a query in the remote database.
    pub fn odbc_query(&self, remote_sql: &str, options: &str) -> Result<Rows> {
        self.query(&Self::odbc_query_sql(remote_sql, options))
    }

    /// Prepares a call of `odbc_query`.
    pub fn prepare_odbc_query(&self, remote_sql: &str, options: &str) -> Result<PreparedStatement<'_>> {
        self.connection
            .prepare(Self::odbc_query_sql(remote_sql, options), false)
    }

    pub fn close(&self) -> Result<()> {
        self.query("SELECT odbc_close(getvariable('conn'))").map(drop)
    }
}

impl Drop for Scanner {
    fn drop(&mut self) {
        // Closing twice is allowed, an error here would hide the failure of the test
        let _ = self.close();
    }
}

pub fn query(connection: &Connection, sql: &str) -> Result<Rows> {
    Rows::fetch(connection.query(sql, Parameters::None)?)
}

pub fn execute(statement: &PreparedStatement<'_>, params: &[&dyn QueryParameter]) -> Result<Rows> {
    Rows::fetch(statement.execute(Parameters::positional(params))?)
}

/// The error of a query that must fail.
#[track_caller]
pub fn expect_error(result: Result<Rows>) -> Error {
    match result {
        Ok(rows) => panic!("the query returned {} rows instead of an error", rows.len()),
        Err(error) => error,
    }
}

/// All rows of a result; reading a value with another type than the column has panics.
pub struct Rows {
    schema: Schema,
    chunks: Vec<DataChunk<'static>>,
}

impl Rows {
    pub fn fetch(mut result: QueryResult<'_>) -> Result<Self> {
        let mut chunks = Vec::new();
        while let Some(chunk) = result.next_chunk()? {
            chunks.push(chunk);
        }
        Ok(Self {
            schema: result.schema()?,
            chunks,
        })
    }

    pub fn len(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.row_count().unwrap()).sum()
    }

    pub fn type_name(&self, column: usize) -> String {
        self.schema.field_type(column).unwrap().to_text().unwrap()
    }

    #[track_caller]
    fn read<T, R>(&self, column: usize, row: usize, convert: impl FnOnce(T::Ref<'_>) -> R) -> Option<R>
    where
        T: ReadableNativeElement,
    {
        let mut offset = row;
        for chunk in &self.chunks {
            let rows = chunk.row_count().unwrap();
            if offset < rows {
                let vector = chunk.get_vector_at::<T>(column).unwrap_or_else(|error| {
                    panic!(
                        "cannot read column {column} of type {}: {error}",
                        self.type_name(column)
                    )
                });
                return vector.reader().unwrap().get(offset).unwrap().map(convert);
            }
            offset -= rows;
        }
        panic!("row {row} of a result with {} rows", self.len());
    }

    #[track_caller]
    pub fn bool(&self, column: usize, row: usize) -> Option<bool> {
        self.read::<bool, _>(column, row, |value| *value)
    }

    #[track_caller]
    pub fn u8(&self, column: usize, row: usize) -> Option<u8> {
        self.read::<u8, _>(column, row, |value| *value)
    }

    #[track_caller]
    pub fn i64(&self, column: usize, row: usize) -> Option<i64> {
        self.read::<i64, _>(column, row, |value| *value)
    }

    #[track_caller]
    pub fn f64(&self, column: usize, row: usize) -> Option<f64> {
        self.read::<f64, _>(column, row, |value| *value)
    }

    /// Reads the type that [`Dbms::cast_bigint`] has in the results of the database.
    #[track_caller]
    pub fn bigint(&self, dbms: Dbms, column: usize, row: usize) -> Option<i64> {
        match dbms {
            Dbms::MariaDb if self.type_name(column) == "INTEGER" => {
                self.read::<i32, _>(column, row, |value| i64::from(*value))
            }
            Dbms::Oracle | Dbms::Snowflake => self
                .decimal(column, row)
                .map(|value| i64::try_from(value).expect("value of 64 bits")),
            _ => self.i64(column, row),
        }
    }

    #[track_caller]
    pub fn text(&self, column: usize, row: usize) -> Option<String> {
        self.read::<String, _>(column, row, |value| value.to_owned())
    }

    #[track_caller]
    pub fn blob(&self, column: usize, row: usize) -> Option<Vec<u8>> {
        self.read::<BlobValue, _>(column, row, |value| value.to_vec())
    }

    /// The days since 1970-01-01.
    #[track_caller]
    pub fn date(&self, column: usize, row: usize) -> Option<i32> {
        self.read::<DateValue, _>(column, row, |value| value.0)
    }

    /// The unscaled value of a `DECIMAL` of any width.
    #[track_caller]
    pub fn decimal(&self, column: usize, row: usize) -> Option<i128> {
        let type_name = self.type_name(column);
        let width = type_name
            .strip_prefix("DECIMAL(")
            .and_then(|rest| rest.split(',').next())
            .and_then(|width| width.parse::<u8>().ok());
        match width {
            Some(1..=4) => self.read::<ShortDecimal, _>(column, row, |value| i128::from(value.0)),
            Some(5..=9) => self.read::<WordDecimal, _>(column, row, |value| i128::from(value.0)),
            Some(10..=18) => self.read::<LongDecimal, _>(column, row, |value| i128::from(value.0)),
            Some(_) => self.read::<HugeDecimal, _>(column, row, |value| value.0),
            None => panic!("column {column} is not DECIMAL but {type_name}"),
        }
    }
}

/// A `DECIMAL` parameter.
pub fn decimal_param(value: i128, width: u8, scale: u8) -> DecimalValue {
    DecimalValue::new(value, width, scale)
}
