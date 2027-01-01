//! `odbc_copy`: loads the result of a DuckDB query into a table of a data source.

mod copier;
mod options;
mod source;
mod sql;
mod transaction;
mod type_mapping;

use std::sync::Mutex;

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
};

use self::{
    copier::{Copier, Progress},
    options::CopyOptions,
    transaction::CopyTransaction,
};
use super::CATEGORY;
use crate::{
    arguments::{binder_error, constant, optional, positional},
    connection::{ConnectionArgument, ScanLease, verify_external_access},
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
                let transaction = CopyTransaction::begin(connection, bound.options.copy_in_transaction)?;
                let start = || {
                    let mut copier = Box::new(Copier::start(&scan.lease, bound, transaction)?);
                    let progress = copier.copy_chunk(connection, bound)?;
                    Ok((copier, progress))
                };
                let (copier, progress) = transaction.roll_back_on_error(connection, start())?;
                progress.write(output)?;
                ScanState::after(copier, &progress)
            }
            ScanState::Copying(mut copier) => {
                let progress = copier.copy_chunk(connection, bound);
                let progress = copier.transaction().roll_back_on_error(connection, progress)?;
                progress.write(output)?;
                ScanState::after(copier, &progress)
            }
            ScanState::Copied(copier) => {
                copier.transaction().commit(connection)?;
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
