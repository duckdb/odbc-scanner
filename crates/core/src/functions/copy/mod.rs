//! `odbc_copy`: loads the result of a DuckDB query into a table of a data source.

mod options;
mod source;
mod sql;
mod type_mapping;

use std::{sync::Mutex, time::Instant};

use duckdb_neo::{
    DuckDBType, Error, Result,
    connection::{Context, FunctionRegistrar},
    data_chunk::DataChunk,
    logical_type::LogicalType,
    signature::{FunctionDocumentationBuilder, SignatureBuilder},
    table_function::{
        DataSourceResult, TableBindInput, TableExecInput, TableFunctionBuilder, TableFunctionCallbacks,
        TableInitGlobalInput,
    },
    types::{Any, List, Map},
    vector::{Unknown, Vector, WritableNativeElement},
};
use odbc_defs::*;

use self::{
    options::CopyOptions,
    source::SourceReader,
    sql::{create_table_statement, insert_statement},
};
use super::CATEGORY;
use crate::{
    arguments::{binder_error, constant, optional, positional},
    connection::{
        Connection, ConnectionArgument, ConnectionStatement, Lease, ScanLease, TransactionEnd, verify_external_access,
    },
    param::{ParamSet, column_params, expected_types},
    quirks::Quirks,
    sync::lock,
};

struct Copy;

pub fn register<C: FunctionRegistrar>(link: &C) -> Result<()> {
    let documentation = FunctionDocumentationBuilder::new()
        .description(
            "Loads the result of a DuckDB query, or a file, into a table of an ODBC data source. The connection is an \
             id from odbc_connect() or a connection string. Returns a row with the progress for each chunk.",
        )
        .add_example(
            "",
            "FROM odbc_copy(getvariable('conn'), source_file='data.parquet', dest_table='tab1', create_table=TRUE)",
        )
        .add_category(CATEGORY);
    let signature = SignatureBuilder::new()
        .param(positional::<Any>("connection"))
        .param(optional::<String>("source_conn_string"))
        .param(optional::<String>("source_file"))
        .param(optional::<String>("source_query"))
        .param(optional::<List<String>>("source_queries"))
        .param(optional::<u64>("source_limit"))
        .param(optional::<u32>("batch_size"))
        .param(optional::<bool>("use_insert_all"))
        .param(optional::<bool>("use_insert_union"))
        .param(optional::<String>("dummy_table_name"))
        .param(optional::<bool>("copy_in_transaction"))
        .param(optional::<u64>("max_records_in_transaction"))
        .param(optional::<String>("dest_table"))
        .param(optional::<String>("dest_query"))
        .param(optional::<String>("dest_query_single"))
        .param(optional::<bool>("create_table"))
        .param(optional::<Map<String, String>>("column_types"))
        .param(optional::<String>("column_quotes"))
        .param(optional::<bool>("commit_after_create_table"))
        .param(optional::<bool>("close_connection"))
        .param(optional::<bool>("decimal_params_as_chars"))
        .param(optional::<bool>("integral_params_as_decimals"))
        .documentation(documentation);
    TableFunctionBuilder::new("odbc_copy", signature, Copy).register(link)
}

struct BoundCopy {
    connection_id: i64,
    close_connection: bool,
    quirks: Quirks,
    options: CopyOptions,
}

/// One run of the function. It keeps the connection from being used or closed by others.
struct Scan {
    // Dropped first, since the statement in it is freed when the lease ends.
    state: Mutex<ScanState>,
    lease: ScanLease,
}

enum ScanState {
    Pending,
    Copying(Box<Copier>),
    /// Every row is inserted. The transaction still has to be committed.
    Copied(Box<Copier>),
    Finished,
}

impl ScanState {
    fn after(copier: Box<Copier>, progress: &Progress) -> Self {
        if progress.completed {
            Self::Copied(copier)
        } else {
            Self::Copying(copier)
        }
    }
}

impl TableFunctionCallbacks for Copy {
    type BindData = BoundCopy;
    type GlobalState = Scan;
    type LocalState = ();

    fn bind(&self, context: &Context, input: TableBindInput<'_>) -> Result<BoundCopy> {
        bind(context, &input).map_err(binder_error)
    }

    fn init_global_state(&self, _context: &Context, input: TableInitGlobalInput<'_, Self>) -> Result<Option<Scan>> {
        let bound = input.bind_data()?;
        Ok(Some(Scan {
            state: Mutex::new(ScanState::Pending),
            lease: ScanLease::take("odbc_copy", bound.connection_id, bound.close_connection)?,
        }))
    }

    fn exec(
        &self,
        _context: &Context,
        input: TableExecInput<'_, Self>,
        _local_state: Option<&mut ()>,
        output: &mut DataChunk<'_>,
    ) -> Result<DataSourceResult> {
        let bound = input.bind_data()?;
        let scan = input
            .global_state()?
            .ok_or_else(|| Error::internal("odbc_copy runs without its state"))?;
        let connection = scan.lease.connection();
        let mut state = lock(&scan.state);

        *state = match std::mem::replace(&mut *state, ScanState::Finished) {
            ScanState::Pending => {
                let original_autocommit = begin(connection, &bound.options)?;
                let copy = || {
                    let mut copier = Box::new(Copier::start(&scan.lease, bound, original_autocommit)?);
                    let progress = copier.copy_chunk(connection, bound)?;
                    Ok((copier, progress))
                };
                let (copier, progress) = roll_back_on_error(copy(), connection, bound, original_autocommit)?;
                progress.write(output)?;
                ScanState::after(copier, &progress)
            }
            ScanState::Copying(mut copier) => {
                let original_autocommit = copier.original_autocommit;
                let progress = copier.copy_chunk(connection, bound);
                let progress = roll_back_on_error(progress, connection, bound, original_autocommit)?;
                progress.write(output)?;
                ScanState::after(copier, &progress)
            }
            ScanState::Copied(copier) => {
                if bound.options.copy_in_transaction {
                    connection.end_transaction(TransactionEnd::Commit)?;
                    connection.set_autocommit(copier.original_autocommit, "SQL_ATTR_AUTOCOMMIT")?;
                }
                ScanState::Finished
            }
            ScanState::Finished => ScanState::Finished,
        };
        Ok(DataSourceResult::Implicit)
    }
}

fn bind(context: &Context, input: &TableBindInput<'_>) -> Result<BoundCopy> {
    verify_external_access(context)?;
    let arguments = input.arguments();
    let connection = ConnectionArgument::resolve("odbc_copy", &constant(arguments, 0)?)?;
    let dbms = connection.lease.connection().dbms();
    let (options, quirks) = CopyOptions::parse(context, arguments, dbms)?;
    let close_connection = connection.close_after("odbc_copy", options.close_connection)?;

    let columns: [(&str, LogicalType); 5] = [
        ("completed", bool::logical_type(context)?),
        ("rows_processed", u64::logical_type(context)?),
        ("elapsed_seconds", f32::logical_type(context)?),
        ("rows_per_second", f32::logical_type(context)?),
        ("table_ddl", String::logical_type(context)?),
    ];
    for (name, logical_type) in &columns {
        input.add_result_column(name, logical_type)?;
    }
    Ok(BoundCopy {
        connection_id: connection.lease.id(),
        close_connection,
        quirks,
        options,
    })
}

/// Turns autocommit off, if the copy shall be a transaction. Returns the mode to restore.
fn begin(connection: &Connection, options: &CopyOptions) -> Result<SQLUINTEGER> {
    if !options.copy_in_transaction {
        return Ok(SQL_AUTOCOMMIT_DEFAULT);
    }
    let original = connection.autocommit()?;
    connection.set_autocommit(SQL_AUTOCOMMIT_OFF, "SQL_ATTR_AUTOCOMMIT")?;
    Ok(original)
}

/// Ends the transaction of a failed copy. The error stays the one that made the copy fail.
fn roll_back_on_error<T>(
    result: Result<T>,
    connection: &Connection,
    bound: &BoundCopy,
    original_autocommit: SQLUINTEGER,
) -> Result<T> {
    // Errors of the source instance lose their class: a fatal one must not end the instance of the caller.
    let error = match result.map_err(|error| Error::invalid_input(error.message)) {
        Err(error) if bound.options.copy_in_transaction => error,
        result => return result,
    };
    let also = |step: &str, other: Error| {
        Error::invalid_input(format!("{} (also, {step} failed: {})", error.message, other.message))
    };
    connection
        .end_transaction(TransactionEnd::Rollback)
        .map_err(|other| also("Rollback", other))?;
    connection
        .set_autocommit(original_autocommit, "SQL_ATTR_AUTOCOMMIT")
        .map_err(|other| also("SetTransactionMode", other))?;
    Err(error)
}

/// What a call of the function reports.
struct Progress {
    completed: bool,
    rows: u64,
    elapsed_seconds: f64,
    rows_per_second: f64,
    create_table: Option<String>,
}

impl Progress {
    /// Writes the only row of a chunk.
    fn write(&self, output: &mut DataChunk<'_>) -> Result<()> {
        fn write<T: WritableNativeElement>(vector: Vector<'_, Unknown>, value: Option<&T::Write>) -> Result<()> {
            let mut vector = vector.cast::<T>()?;
            vector.set_size(1)?;
            vector.writer()?.set_option(0, value)
        }

        let [completed, rows, elapsed_seconds, rows_per_second, create_table] =
            output.get_vector_array_mut([0, 1, 2, 3, 4])?;
        write::<bool>(completed, Some(&self.completed))?;
        write::<u64>(rows, Some(&self.rows))?;
        write::<f32>(elapsed_seconds, Some(&(self.elapsed_seconds as f32)))?;
        write::<f32>(rows_per_second, Some(&(self.rows_per_second as f32)))?;
        write::<String>(create_table, self.create_table.as_deref())
    }
}

/// The state of a running copy.
struct Copier {
    insert: Insert,
    /// The parameters of a statement that inserts as many rows as the prepared one.
    batch: ParamSet,
    /// The parameters of a statement that inserts one row at a time.
    single: ParamSet,
    source: SourceReader,
    create_table: Option<String>,
    original_autocommit: SQLUINTEGER,
    started: Instant,
    inserted: u64,
    inserted_in_transaction: u64,
}

impl Copier {
    /// Opens the source, creates the table and prepares the first statement.
    fn start(lease: &Lease, bound: &BoundCopy, original_autocommit: SQLUINTEGER) -> Result<Self> {
        let options = &bound.options;
        let source = SourceReader::open(&options.source)?;
        let statement = lease.statement()?;

        let mut create_table = None;
        if options.create_table {
            let query = create_table_statement(options, source.columns())?;
            // SAFETY: no parameters are bound.
            unsafe { statement.execute_direct(&query) }
                .map_err(|ret| statement.error(format!("'SQLExecDirectW' failed, query: '{query}'"), ret))?;
            if options.copy_in_transaction && options.commit_after_create_table {
                lease.connection().end_transaction(TransactionEnd::Commit)?;
            }
            create_table = Some(query);
        }

        let mut copier = Self {
            insert: Insert::new(statement),
            batch: ParamSet::default(),
            single: ParamSet::default(),
            source,
            create_table,
            original_autocommit,
            started: Instant::now(),
            inserted: 0,
            inserted_in_transaction: 0,
        };
        copier.prepare(bound, options.batch_rows(copier.source.chunk_rows()))?;
        copier.insert.describe_parameters()?;
        copier.single.resize(copier.source.columns().len());
        copier.started = Instant::now();
        Ok(copier)
    }

    fn prepare(&mut self, bound: &BoundCopy, rows: usize) -> Result<()> {
        let query = insert_statement(&bound.options, self.source.columns(), rows)?;
        self.insert.prepare(query, rows)?;
        self.batch.forget_bindings();
        self.single.forget_bindings();
        Ok(())
    }

    /// Inserts the rows of the current chunk of the source and moves on to the next one.
    fn copy_chunk(&mut self, connection: &Connection, bound: &BoundCopy) -> Result<Progress> {
        let started = Instant::now();
        let rows = self.source.chunk_rows();
        if let Some(chunk) = self.source.take_chunk() {
            self.insert_chunk(&chunk, rows, connection, bound)?;
        }

        let completed = !self.source.next_chunk()?;
        if !completed {
            let batch_rows = bound.options.batch_rows(self.source.chunk_rows());
            if batch_rows != self.insert.rows {
                self.prepare(bound, batch_rows)?;
                self.insert.describe_parameters()?;
            }
        }

        let (measured_rows, since) = if completed {
            (self.inserted, self.started)
        } else {
            (rows as u64, started)
        };
        let millis = |since: Instant| since.elapsed().as_millis() as f64;
        Ok(Progress {
            completed,
            rows: self.inserted,
            elapsed_seconds: millis(self.started) / 1000.0,
            rows_per_second: measured_rows as f64 / millis(since) * 1000.0,
            create_table: if completed { self.create_table.take() } else { None },
        })
    }

    fn insert_chunk(
        &mut self,
        chunk: &DataChunk<'_>,
        rows: usize,
        connection: &Connection,
        bound: &BoundCopy,
    ) -> Result<()> {
        let quirks = &bound.quirks;
        let width = self.source.columns().len();
        let columns: Vec<_> = (0..width)
            .map(|index| column_params(chunk, index, quirks))
            .collect::<Result<_>>()?;

        let mut next = 0;
        while next < rows {
            let batch_rows = self.insert.rows.min(rows - next);
            if self.batch.len() != self.insert.rows * width {
                self.batch.resize(self.insert.rows * width);
            }
            for row in 0..batch_rows {
                for (index, column) in columns.iter().enumerate() {
                    self.batch.set(row * width + index, column(next + row)?);
                }
            }
            self.insert_batch(bound, batch_rows, width)?;
            next += batch_rows;

            self.inserted += batch_rows as u64;
            self.inserted_in_transaction += batch_rows as u64;
            let limit = bound.options.max_records_in_transaction;
            if bound.options.copy_in_transaction && limit > 0 && self.inserted_in_transaction > limit {
                connection.end_transaction(TransactionEnd::Commit)?;
                self.inserted_in_transaction = 0;
            }
        }
        Ok(())
    }

    /// Inserts the first `rows` rows of the batch. The last rows of a chunk can need another statement.
    fn insert_batch(&mut self, bound: &BoundCopy, rows: usize, width: usize) -> Result<()> {
        if rows == self.insert.rows {
            return self.insert.execute(&mut self.batch, &bound.quirks);
        }

        self.batch.resize(rows * width);
        let statement_rows = bound.options.batch_rows(rows);
        self.prepare(bound, statement_rows)?;
        self.insert
            .expected_types
            .resize(statement_rows * width, SQL_UNKNOWN_TYPE);
        if statement_rows > 1 {
            return self.insert.execute(&mut self.batch, &bound.quirks);
        }
        for row in 0..rows {
            for index in 0..width {
                self.single.set(index, self.batch.take(row * width + index));
            }
            self.insert.execute(&mut self.single, &bound.quirks)?;
        }
        Ok(())
    }
}

/// The statement that inserts rows.
struct Insert {
    statement: ConnectionStatement,
    query: String,
    /// How many rows it inserts at once.
    rows: usize,
    expected_types: Vec<SQLSMALLINT>,
}

impl Insert {
    fn new(statement: ConnectionStatement) -> Self {
        Self {
            statement,
            query: String::new(),
            rows: 0,
            expected_types: Vec::new(),
        }
    }

    /// The parameters that were bound have to be bound again afterwards.
    fn prepare(&mut self, query: String, rows: usize) -> Result<()> {
        self.statement.prepare(&query).map_err(|ret| {
            self.statement
                .error(format!("'SQLPrepare' failed, query: '{query}'"), ret)
        })?;
        self.query = query;
        self.rows = rows;
        Ok(())
    }

    fn describe_parameters(&mut self) -> Result<()> {
        self.expected_types = expected_types(&self.statement, &self.query)?;
        Ok(())
    }

    fn execute(&self, params: &mut ParamSet, quirks: &Quirks) -> Result<()> {
        let Self { statement, query, .. } = self;
        params.expect_types(&self.expected_types, quirks, query)?;
        // SAFETY: the parameters live next to the statement, and resizing them drops the bindings.
        unsafe { params.bind(statement, quirks, query)? };
        // Some drivers cannot end a transaction while the cursor of the last execution is open.
        statement
            .close_cursor()
            .map_err(|ret| statement.error(format!("'SQLFreeStmt' with SQL_CLOSE failed, query: '{query}'"), ret))?;
        // SAFETY: the bound parameters are live, and `params` is borrowed exclusively.
        unsafe { statement.execute() }
            .map_err(|ret| statement.error(format!("'SQLExecute' failed, query: '{query}'"), ret))
    }
}
