//! Reading the rows to copy with a DuckDB instance of its own.

use duckdb_neo::{
    Error, Parameters, Result,
    connection::{Connection, SettingScope},
    data_chunk::DataChunk,
    environment::{Environment, StorageLocation},
    logical_type::LogicalTypeID,
    query_result::QueryResult,
    types::DecimalSignature,
    vector::Unknown,
};

use super::options::SourceOptions;
use crate::arguments::type_id;

/// A column of the source query.
pub struct SourceColumn {
    pub name: String,
    pub type_id: LogicalTypeID,
    pub decimal: Option<DecimalSignature>,
}

/// Reads the result of the source query chunk by chunk.
pub struct SourceReader {
    /// `None` between two executions of the query. Declared before the connection it reads from, so that it is
    /// dropped first.
    result: Option<OpenResult>,
    connection: Box<Connection>,
    query: String,
    limit: u64,
    /// The query as it was last executed.
    current_query: String,
    offset: u64,
    /// How many chunks the current result returned.
    chunks: u64,
    chunk: Option<DataChunk<'static>>,
    chunk_rows: usize,
    exhausted: bool,
    columns: Vec<SourceColumn>,
}

/// A result that is stored next to its connection.
struct OpenResult(QueryResult<'static>);

// SAFETY: DuckDB does not bind results to a thread, and the reader is used by one thread at a time.
unsafe impl Send for OpenResult {}

impl SourceReader {
    /// Opens the database, runs the preparing statements and reads the first chunk.
    pub fn open(options: &SourceOptions) -> Result<Self> {
        let location = match options.database.as_str() {
            ":memory:" => StorageLocation::InMemory,
            path => StorageLocation::OnDisk(path.to_owned()),
        };
        let instance = Environment::new()?.open(location)?;
        instance
            .config()?
            .set_text("threads", "1", SettingScope::Default)?;
        let connection = Box::new(instance.connect()?);

        for (index, query) in options.preparation.iter().enumerate() {
            run_all(&connection, query)
                .and_then(|mut result| result.drain())
                .map_err(|error| {
                    Error::invalid_input(format!(
                        "'odbc_copy' error: source prep query failure, index: {index}, sql: '{query}', message: '{}'",
                        error.message
                    ))
                })?;
        }

        let mut reader = Self {
            result: None,
            connection,
            query: options.query.clone(),
            limit: options.limit,
            current_query: String::new(),
            offset: 0,
            chunks: 0,
            chunk: None,
            chunk_rows: 0,
            exhausted: false,
            columns: Vec::new(),
        };
        reader.next_chunk()?;
        if reader.chunk.is_some()
            && let Some(OpenResult(result)) = &reader.result
        {
            reader.columns = source_columns(result)?;
        }
        Ok(reader)
    }

    /// The columns of the query. There are none when it returned no rows.
    pub fn columns(&self) -> &[SourceColumn] {
        &self.columns
    }

    /// The number of rows in the current chunk.
    pub fn chunk_rows(&self) -> usize {
        self.chunk_rows
    }

    /// Hands out the current chunk, with flat vectors.
    pub fn take_chunk(&mut self) -> Option<DataChunk<'static>> {
        self.chunk.take()
    }

    /// Reads the next chunk. Returns `false` when there are no more rows.
    pub fn next_chunk(&mut self) -> Result<bool> {
        if self.exhausted {
            return Ok(false);
        }
        if self.result.is_none() {
            self.execute()?;
        }
        let mut chunk = self.fetch()?;
        if chunk.is_none() && self.limit > 0 && self.chunk_rows as u64 * self.chunks >= self.limit {
            // The query returned as many rows as it may, so there can be more.
            self.execute()?;
            chunk = self.fetch()?;
        }

        let Some(mut chunk) = chunk else {
            self.exhausted = true;
            return Ok(false);
        };
        for index in 0..chunk.col_count() {
            chunk.get_vector_at_mut::<Unknown>(index)?.flatten()?;
        }
        self.chunks += 1;
        self.chunk_rows = chunk.row_count()?;
        self.chunk = Some(chunk);
        Ok(self.chunk_rows > 0)
    }

    /// Executes the query for the next `limit` rows.
    fn execute(&mut self) -> Result<()> {
        self.result = None;
        self.chunks = 0;
        self.current_query = if self.limit > 0 {
            format!(
                "{}\nLIMIT {} OFFSET {}",
                self.query, self.limit, self.offset
            )
        } else {
            self.query.clone()
        };
        let connection: *const Connection = &*self.connection;
        // SAFETY: the connection is boxed, never replaced, and dropped after the result.
        let connection: &'static Connection = unsafe { &*connection };
        let result =
            run_all(connection, &self.current_query).map_err(|error| self.query_error(error))?;
        self.result = Some(OpenResult(result));
        self.offset += self.limit;
        Ok(())
    }

    fn fetch(&mut self) -> Result<Option<DataChunk<'static>>> {
        let Some(OpenResult(result)) = &mut self.result else {
            return Ok(None);
        };
        result.next_chunk().map_err(|error| self.query_error(error))
    }

    fn query_error(&self, error: Error) -> Error {
        Error::invalid_input(format!(
            "'odbc_copy' error: source query failure, sql: '{}', message: '{}'",
            self.current_query, error.message
        ))
    }
}

/// Runs every statement in `sql` and returns the result of the last one.
fn run_all<'c>(connection: &'c Connection, sql: &str) -> Result<QueryResult<'c>> {
    let mut last: Option<QueryResult<'c>> = None;
    for statement in connection.parse(sql)? {
        if let Some(mut result) = last.take() {
            result.drain()?;
        }
        last = Some(statement?.query(connection, Parameters::None)?);
    }
    last.ok_or_else(|| Error::invalid_input("No statements to execute"))
}

fn source_columns(result: &QueryResult<'_>) -> Result<Vec<SourceColumn>> {
    let fields = result.schema()?.get_all()?;
    fields
        .into_iter()
        .map(|(name, logical_type)| {
            let type_id = type_id(&logical_type)?;
            let decimal = (type_id == LogicalTypeID::Decimal)
                .then(|| DecimalSignature::from_logical_type(&logical_type))
                .transpose()?;
            Ok(SourceColumn {
                name,
                type_id,
                decimal,
            })
        })
        .collect()
}
