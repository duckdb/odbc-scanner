//! `odbc_query`: runs a query on a data source and returns its rows.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use duckdb_neo::{
    DuckDBType, Error, Result,
    connection::{Context, FunctionRegistrar},
    data_chunk::DataChunk,
    signature::{FunctionDocumentationBuilder, SignatureBuilder},
    table_function::{
        DataSourceResult, TableBindInput, TableExecInput, TableFunctionBuilder,
        TableFunctionCallbacks, TableInitGlobalInput,
    },
    types::Any,
    vector::Unknown,
};

use super::CATEGORY;
use crate::{
    arguments::{binder_error, constant, named, named_any, optional, optional_any, positional},
    column::{Column, check_same},
    connection::{Cancellable, ConnectionArgument, Lease, verify_external_access},
    fetch::{ColumnFetcher, Source, column_fetcher},
    odbc::Statement,
    param::{ParamSet, expected_types},
    quirks::Quirks,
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

/// The prepared statement and the buffers it reads from and writes to. Fields drop in order, so the statement goes
/// before the buffers it is bound to.
struct Execution {
    /// `None` once the connection was closed.
    statement: Option<Statement>,
    query: String,
    quirks: Quirks,
    params: ParamSet,
    fetchers: Vec<Box<dyn ColumnFetcher>>,
}

/// One run of the query. It keeps the connection from being used or closed by others.
struct Scan {
    state: Mutex<ScanState>,
    close_connection: bool,
    execution: Arc<Mutex<Execution>>,
    lease: Option<Lease>,
    cancellable: Option<Cancellable>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Pending,
    Fetching,
    Finished,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancellable = None;
        if self.close_connection {
            lock(&self.execution).statement = None;
            if let Some(lease) = self.lease.take() {
                lease.close();
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl TableFunctionCallbacks for Query {
    type BindData = BoundQuery;
    type GlobalState = Scan;
    type LocalState = ();

    fn bind(&self, context: &Context, input: TableBindInput<'_>) -> Result<BoundQuery> {
        bind(context, &input).map_err(binder_error)
    }

    fn init_global_state(
        &self,
        _context: &Context,
        input: TableInitGlobalInput<'_, Self>,
    ) -> Result<Option<Scan>> {
        let bound = input.bind_data()?;
        let id = bound.connection_id;
        let not_found = || {
            Error::invalid_input(format!(
                "'odbc_query' error: ODBC connection not found on global init, id: {id}"
            ))
        };
        let lease = Lease::take(id).ok_or_else(not_found)?;
        let cancellable = lock(&bound.execution)
            .statement
            .as_ref()
            .map(|statement| Cancellable::new(id, statement));
        Ok(Some(Scan {
            state: Mutex::new(ScanState::Pending),
            close_connection: bound.close_connection,
            execution: Arc::clone(&bound.execution),
            lease: Some(lease),
            cancellable,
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
    let query: String = constant(arguments, 1)?.get()?.ok_or_else(|| {
        Error::invalid_input("'odbc_query' error: specified SQL query must be not NULL")
    })?;

    let statement = connection.lease.connection().statement()?;
    statement
        .prepare(&query)
        .map_err(|ret| statement.error(format!("'SQLPrepare' failed, query: '{query}'"), ret))?;

    let ignore_exec_failure = named(arguments, "ignore_exec_failure")?.unwrap_or(false);
    let close_connection =
        connection.close_after("odbc_query", named(arguments, "close_connection")?)?;
    let quirks = Quirks::resolve(connection.lease.connection().dbms(), arguments)?;
    let params = named_any(arguments, "params")?
        .map(|params| ParamSet::from_struct(&params, &quirks))
        .transpose()?;

    let mut columns = Column::describe_all(&statement, &query)?;
    // The driver of SQL Server crashes when parameters are described before columns.
    let params = match params {
        Some(mut params) => {
            params.expect_types(&expected_types(&statement, &query)?, &quirks, &query)?;
            params
        }
        None => ParamSet::default(),
    };

    let mut fetchers = Vec::with_capacity(columns.len());
    for (index, column) in (1..).zip(&mut columns) {
        let kind = column.resolve(&quirks, &query)?;
        input.add_result_column(&column.name, &column.logical_type(kind, context)?)?;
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
            statement: Some(statement),
            query,
            quirks,
            params,
            fetchers,
        })),
    })
}

impl Execution {
    /// Executes the statement. When it has no columns, writes the number of changed rows.
    fn start(&mut self, bound: &BoundQuery, output: &mut DataChunk<'_>) -> Result<ScanState> {
        let Self {
            statement,
            query,
            quirks,
            params,
            fetchers,
        } = self;
        let statement = statement.as_ref().ok_or_else(closed)?;

        params.forget_bindings();
        // SAFETY: the parameters live next to the statement, which is freed first, and are not resized.
        unsafe { params.bind(statement, quirks, query)? };
        if quirks.reset_stmt_before_execute {
            statement.close_cursor().map_err(|ret| {
                let what = format!(
                    "'SQLFreeStmt' with SQL_CLOSE (reset_stmt_before_execute) failed, query: '{query}'"
                );
                statement.error(what, ret)
            })?;
        }
        // SAFETY: the bound parameters are live, and the lock on `self` keeps others away from them.
        if let Err(ret) = unsafe { statement.execute() } {
            if bound.ignore_exec_failure {
                return Ok(ScanState::Finished);
            }
            return Err(statement.error(format!("'SQLExecute' failed, query: '{query}'"), ret));
        }

        check_same(
            &bound.columns,
            &Column::describe_all(statement, query)?,
            query,
        )?;
        if bound.columns.is_empty() {
            let count = statement.changed_rows().map_err(|ret| {
                statement.error(
                    format!("'SQLRowCount' failed, DDL/DML query: '{query}'"),
                    ret,
                )
            })?;
            let mut vector = output.get_vector_at_mut::<i64>(0)?;
            vector.set_size(1)?;
            vector.writer()?.set(0, &(count as i64))?;
            return Ok(ScanState::Finished);
        }

        let source = Source {
            statement,
            query,
            quirks,
        };
        for fetcher in fetchers {
            // SAFETY: the fetchers live next to the statement, which is freed first.
            unsafe { fetcher.bind(source)? };
        }
        Ok(ScanState::Fetching)
    }

    fn fetch_chunk(&mut self, output: &mut DataChunk<'_>) -> Result<ScanState> {
        let Self {
            statement,
            query,
            quirks,
            fetchers,
            ..
        } = self;
        let statement = statement.as_ref().ok_or_else(closed)?;
        let source = Source {
            statement,
            query,
            quirks,
        };

        let mut state = ScanState::Fetching;
        for _ in 0..output.capacity()? {
            // SAFETY: the bound columns are live, and the lock on `self` keeps others away from them.
            let has_row = unsafe { statement.fetch() }.map_err(|ret| {
                statement.error(format!("'SQLFetch' failed, query: '{query}'"), ret)
            })?;
            if !has_row {
                statement.close_cursor().map_err(|ret| {
                    statement.error(
                        format!("'SQLFreeStmt' with SQL_CLOSE failed, query: '{query}'"),
                        ret,
                    )
                })?;
                state = ScanState::Finished;
                break;
            }
            for fetcher in fetchers.iter_mut() {
                fetcher.fetch(source)?;
            }
        }
        for (index, fetcher) in fetchers.iter_mut().enumerate() {
            fetcher.write(output.get_vector_at_mut::<Unknown>(index)?)?;
        }
        Ok(state)
    }
}

fn closed() -> Error {
    Error::invalid_input("'odbc_query' error: the ODBC connection of the query was closed")
}
