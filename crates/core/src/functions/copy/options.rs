use std::collections::HashMap;

use duckdb_neo::{
    DuckDBType, Error, Result,
    bind_arguments::BindArguments,
    connection::Context,
    data_chunk::DataChunk,
    logical_type::LogicalTypeID,
    types::{List, Map},
};

use super::type_mapping::{default_column_types, type_from_name};
use crate::{arguments::named, dbms::Dbms, quirks::Quirks, text::trim};

const DEFAULT_BATCH_SIZE: u32 = 16;
/// The vector size of a default DuckDB build.
const DEFAULT_VECTOR_SIZE: usize = 2048;
/// `source_limit` must be a multiple of this.
const SOURCE_LIMIT_STEP: u64 = 2048;

/// What to copy.
pub struct SourceOptions {
    /// The DuckDB database to read from.
    pub database: String,
    /// Statements to run before `query`.
    pub preparation: Vec<String>,
    pub query: String,
    /// How many rows to read by one execution of the query. Zero reads all.
    pub limit: u64,
}

/// The arguments of `odbc_copy`.
pub struct CopyOptions {
    pub source: SourceOptions,
    batch_size: u32,
    /// Insert batches with Oracle's `INSERT ALL`.
    pub use_insert_all: bool,
    /// Insert batches with `UNION ALL` of `SELECT`s.
    pub use_insert_union: bool,
    /// The table for a `SELECT` without a table of its own.
    pub dummy_table: String,
    pub copy_in_transaction: bool,
    /// Commit after this many rows. Zero commits at the end.
    pub max_records_in_transaction: u64,
    pub table: String,
    /// The INSERT statement of the caller, for a whole batch.
    pub batch_query: String,
    /// The INSERT statement of the caller for a single row.
    pub single_query: String,
    pub create_table: bool,
    pub column_types: HashMap<LogicalTypeID, String>,
    pub column_quotes: String,
    pub commit_after_create_table: bool,
    pub close_connection: Option<bool>,
}

impl CopyOptions {
    pub fn parse(
        context: &Context,
        arguments: &BindArguments<'_>,
        dbms: Dbms,
    ) -> Result<(Self, Quirks)> {
        let source = SourceOptions::parse(arguments)?;
        let quirks = Quirks::resolve(dbms, arguments)?;
        let batch_size = parse_batch_size(context, arguments)?;

        let default_dummy_table = match dbms {
            Dbms::Oracle => "dual",
            Dbms::Db2 => "sysibm.sysdummy1",
            Dbms::Firebird => "rdb$database",
            _ => "",
        };
        let text = |name: &str| -> Result<Option<String>> { named(arguments, name) };
        let flag =
            |name: &str, default: bool| Ok::<_, Error>(named(arguments, name)?.unwrap_or(default));

        let table = text("dest_table")?.unwrap_or_default();
        let batch_query = text("dest_query")?.unwrap_or_default();
        if table.is_empty() && batch_query.is_empty() {
            return Err(Error::invalid_input(
                "'odbc_copy' error: either 'dest_table' or `dest_query` option must be specicifed",
            ));
        }
        if !table.is_empty() && !batch_query.is_empty() {
            return Err(Error::invalid_input(
                "'odbc_copy' error: 'dest_table' and `dest_query` options cannot be both specified in the same call",
            ));
        }
        let create_table = flag("create_table", false)?;
        if create_table && table.is_empty() {
            return Err(Error::invalid_input(
                "'odbc_copy' error: when 'create_table=TRUE' the 'dest_table' option must be specified",
            ));
        }

        let options = Self {
            source,
            batch_size,
            use_insert_all: flag("use_insert_all", dbms == Dbms::Oracle)?,
            use_insert_union: flag("use_insert_union", dbms == Dbms::Firebird)?,
            dummy_table: text("dummy_table_name")?
                .unwrap_or_else(|| default_dummy_table.to_owned()),
            copy_in_transaction: flag("copy_in_transaction", true)?,
            max_records_in_transaction: named(arguments, "max_records_in_transaction")?
                .unwrap_or(0),
            table,
            batch_query,
            single_query: text("dest_query_single")?.unwrap_or_default(),
            create_table,
            column_types: parse_column_types(arguments, dbms)?,
            column_quotes: text("column_quotes")?.unwrap_or_else(|| "\"".to_owned()),
            commit_after_create_table: flag("commit_after_create_table", dbms == Dbms::Firebird)?,
            close_connection: named(arguments, "close_connection")?,
        };
        Ok((options, quirks))
    }

    /// How many rows to insert by one statement when `available` rows are left.
    pub fn batch_rows(&self, available: usize) -> usize {
        let batch_size = self.batch_size as usize;
        if batch_size <= available {
            batch_size
        } else if !self.batch_query.is_empty() && !self.single_query.is_empty() {
            1
        } else {
            available
        }
    }
}

fn parse_batch_size(context: &Context, arguments: &BindArguments<'_>) -> Result<u32> {
    let vector_size =
        DataChunk::create(context, [bool::logical_type(context)?], true)?.capacity()?;
    let batch_size = named(arguments, "batch_size")?.unwrap_or(DEFAULT_BATCH_SIZE);
    if batch_size != 0 && vector_size.is_multiple_of(batch_size as usize) {
        return Ok(batch_size);
    }
    let supported = if vector_size == DEFAULT_VECTOR_SIZE {
        "supported values: 1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048".to_owned()
    } else {
        format!("must be a divisor of the engine vector size: {vector_size}")
    };
    Err(Error::invalid_input(format!(
        "'odbc_copy' error: invalid value specified for the 'batch_size' parameter: {batch_size}, {supported}"
    )))
}

fn parse_column_types(
    arguments: &BindArguments<'_>,
    dbms: Dbms,
) -> Result<HashMap<LogicalTypeID, String>> {
    let mut column_types = default_column_types(dbms);
    let Some(Map(entries)) = named::<Map<String, String>>(arguments, "column_types")? else {
        return Ok(column_types);
    };
    if entries.is_empty() {
        return Err(Error::invalid_input(
            "'odbc_copy' error: specified 'column_types' map must be non empty",
        ));
    }

    let mut requested = HashMap::new();
    for (index, (name, column_type)) in entries.iter().enumerate() {
        let error = |what: &str| {
            Error::invalid_input(format!(
                "'odbc_copy' error: 'column_types' map {what}, index: {index}"
            ))
        };
        let name = trim(name);
        if name.is_empty() {
            return Err(error("keys must be not blank"));
        }
        let id = type_from_name(name)?;
        let column_type = column_type
            .as_deref()
            .ok_or_else(|| error("values must be not NULL"))?;
        let column_type = trim(column_type);
        if column_type.is_empty() {
            return Err(error("values must be not blank"));
        }
        requested
            .entry(id)
            .or_insert_with(|| column_type.to_owned());
    }
    column_types.extend(requested);
    Ok(column_types)
}

impl SourceOptions {
    fn parse(arguments: &BindArguments<'_>) -> Result<Self> {
        let text = |name: &str| -> Result<Option<String>> { named(arguments, name) };
        let database = match text("source_conn_string")? {
            Some(database) => {
                let database = trim(&database);
                if database.is_empty() {
                    return Err(Error::invalid_input(
                        "'odbc_copy' error: specified DuckDB connection string must be not empty",
                    ));
                }
                database.to_owned()
            }
            None => ":memory:".to_owned(),
        };

        let file = text("source_file")?;
        let query = text("source_query")?;
        let queries = named::<List<String>>(arguments, "source_queries")?;
        let mut queries = match (file, query, queries) {
            (Some(file), None, None) => vec![file_query(&file)?],
            (None, Some(query), None) => {
                let query = trim(&query);
                if query.is_empty() {
                    return Err(Error::invalid_input(
                        "'odbc_copy' error: specified source query must be not empty",
                    ));
                }
                vec![query.to_owned()]
            }
            (None, None, queries) => trim_queries(queries.unwrap_or_default())?,
            _ => {
                return Err(Error::invalid_input(
                    "'odbc_copy' error: only a single one from the following options can be specified: \
                     'source_file', 'source_query', 'source_queries'",
                ));
            }
        };
        let query = queries.pop().ok_or_else(|| {
            Error::invalid_input("'odbc_copy' error: source queries list must be not empty")
        })?;

        Ok(Self {
            database,
            preparation: queries,
            query,
            limit: parse_source_limit(named(arguments, "source_limit")?)?,
        })
    }
}

fn file_query(file: &str) -> Result<String> {
    let file = trim(file);
    if file.is_empty() {
        return Err(Error::invalid_input(
            "'odbc_copy' error: specified file path must be not empty",
        ));
    }
    Ok(format!("SELECT * FROM '{}'", file.replace('\'', "''")))
}

fn trim_queries(List(queries): List<String>) -> Result<Vec<String>> {
    let queries = queries.iter().enumerate();
    queries
        .map(|(index, query)| match query.as_deref().map(trim) {
            None | Some("") => Err(Error::invalid_input(format!(
                "'odbc_copy' error: specified source query must be not empty, index: {index}"
            ))),
            Some(query) => Ok(query.to_owned()),
        })
        .collect()
}

fn parse_source_limit(limit: Option<u64>) -> Result<u64> {
    match limit {
        None => Ok(0),
        Some(limit) if limit >= SOURCE_LIMIT_STEP && limit.is_multiple_of(SOURCE_LIMIT_STEP) => {
            Ok(limit)
        }
        Some(limit) => Err(Error::invalid_input(format!(
            "'odbc_copy' error: invalid source limit specified: {limit}, must be larger or equal to 2048 and be \
             dividable by 2048 without a remainder"
        ))),
    }
}
