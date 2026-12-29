//! `odbc_list_data_sources`: the data sources (DSNs) registered with the driver manager.

use std::sync::Mutex;

use duckdb_neo::{
    DuckDBType, Error, Result,
    connection::{Context, FunctionRegistrar},
    data_chunk::DataChunk,
    signature::{FunctionDocumentationBuilder, SignatureBuilder},
    table_function::{
        DataSourceResult, TableBindInput, TableExecInput, TableFunctionBuilder, TableFunctionCallbacks,
        TableInitGlobalInput,
    },
};
use odbc_defs::*;

use super::{CATEGORY, Listing};
use crate::odbc::{Environment, LISTING_ATTEMPTS, List};

struct ListDataSources;

pub fn register<C: FunctionRegistrar>(link: &C) -> Result<()> {
    let documentation = FunctionDocumentationBuilder::new()
        .description("Lists the ODBC data sources that are registered in the system.")
        .add_example("", "FROM odbc_list_data_sources()")
        .add_category(CATEGORY);
    let signature = SignatureBuilder::new().documentation(documentation);
    TableFunctionBuilder::new("odbc_list_data_sources", signature, ListDataSources).register(link)
}

struct DataSource {
    name: String,
    description: String,
    kind: &'static str,
}

impl TableFunctionCallbacks for ListDataSources {
    type BindData = ();
    type GlobalState = Mutex<Listing<DataSource>>;
    type LocalState = ();

    fn bind(&self, context: &Context, input: TableBindInput<'_>) -> Result<()> {
        let text = String::logical_type(context)?;
        for name in ["name", "description", "type"] {
            input.add_result_column(name, &text)?;
        }
        Ok(())
    }

    fn init_global_state(
        &self,
        _context: &Context,
        _input: TableInitGlobalInput<'_, Self>,
    ) -> Result<Option<Self::GlobalState>> {
        Ok(Some(Mutex::new(Listing::Pending)))
    }

    fn exec(
        &self,
        _context: &Context,
        input: TableExecInput<'_, Self>,
        _local_state: Option<&mut ()>,
        output: &mut DataChunk<'_>,
    ) -> Result<DataSourceResult> {
        let sources = Listing::next_chunk(input.global_state()?, output.capacity()?, read_data_sources)?;
        let vectors = output.get_vector_array_mut([0, 1, 2])?;
        let columns: [fn(&DataSource) -> &str; 3] = [
            |source| &source.name,
            |source| &source.description,
            |source| source.kind,
        ];
        for (vector, column) in vectors.into_iter().zip(columns) {
            let mut vector = vector.cast::<String>()?;
            vector.set_size(sources.len())?;
            let mut writer = vector.writer()?;

            for (row, source) in sources.iter().enumerate() {
                writer.set(row, column(source))?;
            }
        }
        Ok(DataSourceResult::Implicit)
    }
}

fn read_data_sources() -> Result<Vec<DataSource>> {
    let environment = Environment::new()?;
    let mut sources = read_kind(&environment, SQL_FETCH_FIRST_USER, "USER")?;
    sources.extend(read_kind(&environment, SQL_FETCH_FIRST_SYSTEM, "SYSTEM")?);
    Ok(sources)
}

fn read_kind(environment: &Environment, first: SQLUSMALLINT, kind: &'static str) -> Result<Vec<DataSource>> {
    let entries = environment.list(List::DataSources, first)?.ok_or_else(|| {
        Error::invalid_input(format!(
            "'odbc_list_data_sources' error: unable to read data sources list due to data sources/names/descriptions \
             size mismatch that can be caused by concurrent modifications of the registered data sources, attempts: \
             {LISTING_ATTEMPTS}"
        ))
    })?;
    let sources = entries.into_iter().map(|(name, description)| DataSource {
        name,
        description,
        kind,
    });
    Ok(sources.collect())
}
