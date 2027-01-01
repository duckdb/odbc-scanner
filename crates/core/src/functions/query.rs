//! `odbc_query`: runs a query on a data source and returns its rows.

use std::sync::{Arc, Mutex};

use duckdb_neo::{
    DuckDBType, Error, Result,
    connection::{Context, FunctionRegistrar},
    data_chunk::DataChunk,
    signature::{FunctionDocumentationBuilder, SignatureBuilder},
    table_function::{
        DataSourceResult, TableBindInput, TableExecInput, TableFunctionBuilder, TableFunctionCallbacks,
        TableInitGlobalInput,
    },
    types::Any,
    vector::Unknown,
};
use odbc_defs::SQLRETURN;

use super::CATEGORY;
use crate::{
    arguments::{binder_error, constant, named, named_any, optional, optional_any, positional},
    column::{Column, check_same},
    connection::{Cancellable, ConnectionArgument, ConnectionStatement, ScanLease, verify_external_access},
    fetch::{ColumnFetcher, Source, column_fetcher},
    param::ParamSet,
    quirks::Quirks,
    sync::lock,
};

struct Query;

pub fn register<C: FunctionRegistrar>(link: &C) -> Result<()> {
    let documentation = FunctionDocumentationBuilder::new()
        .description(
            "Runs a query on an ODBC data source and returns its rows, or the number of changed rows. The connection \
             is an id from odbc_connect() or a connection string.",
        )
        .add_example("", "FROM odbc_query(getvariable('conn'), 'SELECT 42')")
        .add_category(CATEGORY);
    let signature = SignatureBuilder::new()
        .param(positional::<Any>("connection"))
        .param(positional::<String>("query"))
        .param(optional::<bool>("ignore_exec_failure"))
        .param(optional::<bool>("close_connection"))
        .param(optional_any("params"));
    let signature = Quirks::add_parameters(signature).documentation(documentation);
    TableFunctionBuilder::new("odbc_query", signature, Query).register(link)
}

/// What one call of the function does.
struct BoundQuery {
    connection_id: i64,
    close_connection: bool,
    ignore_exec_failure: bool,
    columns: Vec<Column>,
    execution: Arc<Mutex<Execution>>,
}

/// The prepared statement and the buffers it reads from and writes to.
struct Execution {
    /// `None` once the connection was closed.
    prepared: Option<PreparedQuery>,
    params: ParamSet,
    fetchers: Vec<Box<dyn ColumnFetcher>>,
}

struct PreparedQuery {
    statement: ConnectionStatement,
    query: String,
    quirks: Quirks,
}

/// One run of the query. It keeps the connection from being used or closed by others.
struct Scan {
    state: Mutex<ScanState>,
    execution: Arc<Mutex<Execution>>,
    // Dropped before the connection is closed.
    _cancellable: Option<Cancellable>,
    lease: ScanLease,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Pending,
    Fetching,
    Finished,
}

impl Drop for Scan {
    fn drop(&mut self) {
        if self.lease.closes_connection() {
            lock(&self.execution).prepared = None;
        }
    }
}

impl TableFunctionCallbacks for Query {
    type BindData = BoundQuery;
    type GlobalState = Scan;
    type LocalState = ();

    fn bind(&self, context: &Context, input: TableBindInput<'_>) -> Result<BoundQuery> {
        bind(context, &input).map_err(binder_error)
    }

    fn init_global_state(&self, _context: &Context, input: TableInitGlobalInput<'_, Self>) -> Result<Option<Scan>> {
        let bound = input.bind_data()?;
        let id = bound.connection_id;
        let lease = ScanLease::take("odbc_query", id, bound.close_connection)?;
        let cancellable = lock(&bound.execution)
            .prepared
            .as_ref()
            .map(|prepared| Cancellable::new(id, &prepared.statement));
        Ok(Some(Scan {
            state: Mutex::new(ScanState::Pending),
            execution: Arc::clone(&bound.execution),
            _cancellable: cancellable,
            lease,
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
            .ok_or_else(|| Error::internal("odbc_query runs without its state"))?;
        let mut state = lock(&scan.state);
        let mut execution = lock(&scan.execution);

        if *state == ScanState::Pending {
            *state = execution.start(bound, output)?;
            if bound.columns.is_empty() {
                // The only row, if any, is the number of changed rows.
                return Ok(DataSourceResult::Implicit);
            }
        }
        if *state == ScanState::Fetching {
            *state = execution.fetch_chunk(output)?;
        }
        Ok(DataSourceResult::Implicit)
    }
}

fn bind(context: &Context, input: &TableBindInput<'_>) -> Result<BoundQuery> {
    verify_external_access(context)?;
    let arguments = input.arguments();
    let connection = ConnectionArgument::resolve("odbc_query", &constant(arguments, 0)?)?;
    let query: String = constant(arguments, 1)?
        .get()?
        .ok_or_else(|| Error::invalid_input("'odbc_query' error: specified SQL query must be not NULL"))?;

    let statement = connection.lease.statement()?;
    statement
        .prepare(&query)
        .map_err(|ret| statement.error(format!("'SQLPrepare' failed, query: '{query}'"), ret))?;

    let ignore_exec_failure = named(arguments, "ignore_exec_failure")?.unwrap_or(false);
    let close_connection = connection.close_after("odbc_query", named(arguments, "close_connection")?)?;
    let quirks = Quirks::resolve(connection.lease.connection().dbms(), arguments)?;
    let params = named_any(arguments, "params")?
        .map(|params| ParamSet::from_struct(&params, &quirks))
        .transpose()?;

    let mut columns = Column::describe_all(&statement, &query)?;
    // The driver of SQL Server crashes when parameters are described before columns.
    let params = match params {
        Some(params) => params.described(&statement, &quirks, &query)?,
        None => ParamSet::default(),
    };

    let mut fetchers = Vec::with_capacity(columns.len());
    for (index, column) in (1..).zip(&mut columns) {
        let kind = column.resolve(&quirks, &query)?;
        input.add_result_column(&column.result_name(index), &column.logical_type(kind, context)?)?;
        fetchers.push(column_fetcher(column, kind, index));
    }
    if columns.is_empty() {
        input.add_result_column("rowcount", &i64::logical_type(context)?)?;
    }

    Ok(BoundQuery {
        connection_id: connection.lease.id(),
        close_connection,
        ignore_exec_failure,
        columns,
        execution: Arc::new(Mutex::new(Execution {
            prepared: Some(PreparedQuery {
                statement,
                query,
                quirks,
            }),
            params,
            fetchers,
        })),
    })
}

impl Execution {
    /// Executes the statement. When it has no columns, writes the number of changed rows.
    fn start(&mut self, bound: &BoundQuery, output: &mut DataChunk<'_>) -> Result<ScanState> {
        let prepared = self.prepared.as_ref().ok_or_else(closed)?;
        let PreparedQuery {
            statement,
            query,
            quirks,
        } = prepared;
        self.fetchers.iter_mut().for_each(|fetcher| fetcher.reset());

        self.params.forget_bindings();
        // SAFETY: the parameters live next to the statement, and are not resized.
        unsafe { self.params.bind(statement, quirks, query)? };
        if quirks.reset_stmt_before_execute {
            prepared.close_cursor(" (reset_stmt_before_execute)")?;
        }
        // SAFETY: the bound parameters are live, and the lock on `self` keeps others away from them.
        if let Err(ret) = unsafe { statement.execute() } {
            if bound.ignore_exec_failure {
                return Ok(ScanState::Finished);
            }
            return Err(prepared.error("'SQLExecute' failed", ret));
        }

        check_same(&bound.columns, &Column::describe_all(statement, query)?, query)?;
        if bound.columns.is_empty() {
            prepared.write_changed_rows(output)?;
            return Ok(ScanState::Finished);
        }
        for fetcher in &mut self.fetchers {
            // SAFETY: the fetchers live next to the statement, and are boxed.
            unsafe { fetcher.bind(prepared.source())? };
        }
        Ok(ScanState::Fetching)
    }

    fn fetch_chunk(&mut self, output: &mut DataChunk<'_>) -> Result<ScanState> {
        let prepared = self.prepared.as_ref().ok_or_else(closed)?;
        let mut state = ScanState::Fetching;

        for _ in 0..output.capacity()? {
            // SAFETY: the bound columns are live, and the lock on `self` keeps others away from them.
            let has_row =
                unsafe { prepared.statement.fetch() }.map_err(|ret| prepared.error("'SQLFetch' failed", ret))?;
            if !has_row {
                prepared.close_cursor("")?;
                state = ScanState::Finished;
                break;
            }
            for fetcher in &mut self.fetchers {
                fetcher.fetch(prepared.source())?;
            }
        }

        for (index, fetcher) in self.fetchers.iter_mut().enumerate() {
            fetcher.write(output.get_vector_at_mut::<Unknown>(index)?)?;
        }
        Ok(state)
    }
}

impl PreparedQuery {
    fn source(&self) -> Source<'_> {
        Source {
            statement: &self.statement,
            query: &self.query,
            quirks: &self.quirks,
        }
    }

    fn error(&self, what: &str, ret: SQLRETURN) -> Error {
        self.statement.error(format!("{what}, query: '{}'", self.query), ret)
    }

    /// `reason` is added to the error.
    fn close_cursor(&self, reason: &str) -> Result<()> {
        self.statement
            .close_cursor()
            .map_err(|ret| self.error(&format!("'SQLFreeStmt' with SQL_CLOSE{reason} failed"), ret))
    }

    fn write_changed_rows(&self, output: &mut DataChunk<'_>) -> Result<()> {
        let count = self.statement.changed_rows().map_err(|ret| {
            let what = format!("'SQLRowCount' failed, DDL/DML query: '{}'", self.query);
            self.statement.error(what, ret)
        })?;
        let mut vector = output.get_vector_at_mut::<i64>(0)?;
        vector.set_size(1)?;
        vector.writer()?.set(0, &(count as i64))
    }
}

fn closed() -> Error {
    Error::invalid_input("'odbc_query' error: the ODBC connection of the query was closed")
}
