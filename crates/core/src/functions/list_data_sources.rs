//! `odbc_list_data_sources`: the data sources (DSNs) registered with the driver manager.

use std::{ptr::null_mut, sync::Mutex};

use duckdb_neo::{
    DuckDBType, Error, Result,
    connection::{Context, FunctionRegistrar},
    data_chunk::DataChunk,
    signature::{FunctionDocumentationBuilder, SignatureBuilder},
    table_function::{
        DataSourceResult, TableBindInput, TableExecInput, TableFunctionBuilder,
        TableFunctionCallbacks, TableInitGlobalInput,
    },
};
use odbc_defs::*;

use super::{CATEGORY, Listing};
use crate::odbc::{Environment, wide::narrow};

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
        let sources =
            Listing::next_chunk(input.global_state()?, output.capacity()?, read_data_sources)?;
        let columns: [fn(&DataSource) -> &str; 3] = [
            |source| &source.name,
            |source| &source.description,
            |source| source.kind,
        ];
        for (index, column) in columns.into_iter().enumerate() {
            let mut vector = output.get_vector_at_mut::<String>(index)?;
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

/// Reads the sources from `first` on. The list can change between reading the lengths and the names.
fn read_kind(
    environment: &Environment,
    first: SQLUSMALLINT,
    kind: &'static str,
) -> Result<Vec<DataSource>> {
    const ATTEMPTS: usize = 4;
    for _ in 0..ATTEMPTS {
        let lengths = read_lengths(environment, first)?;
        if let Some(sources) = read_names(environment, first, kind, &lengths)? {
            return Ok(sources);
        }
    }
    Err(Error::invalid_input(format!(
        "'odbc_list_data_sources' error: unable to read data sources list due to data sources/names/descriptions size \
         mismatch that can be caused by concurrent modifications of the registered data sources, attempts: {ATTEMPTS}"
    )))
}

/// The directions that visit a list from `first` on.
fn directions(first: SQLUSMALLINT) -> impl Iterator<Item = SQLUSMALLINT> {
    std::iter::once(first).chain(std::iter::repeat(SQL_FETCH_NEXT as SQLUSMALLINT))
}

fn read_lengths(environment: &Environment, first: SQLUSMALLINT) -> Result<Vec<[usize; 2]>> {
    let mut lengths = Vec::new();
    for direction in directions(first) {
        let (mut name, mut description) = (-1, -1);
        // SAFETY: the environment is live, and only lengths are requested.
        let ret = unsafe {
            environment.manager().SQLDataSourcesW(
                environment.raw(),
                direction,
                null_mut(),
                0,
                &mut name,
                null_mut(),
                0,
                &mut description,
            )
        };
        if ret == SQL_NO_DATA {
            break;
        }
        let (Ok(name), Ok(description)) = (usize::try_from(name), usize::try_from(description))
        else {
            return Err(environment.error("'SQLDataSourcesW' length failed", ret));
        };
        lengths.push([name, description]);
    }
    Ok(lengths)
}

/// Reads as many sources as there are lengths. Returns `None` when they do not match.
fn read_names(
    environment: &Environment,
    first: SQLUSMALLINT,
    kind: &'static str,
    lengths: &[[usize; 2]],
) -> Result<Option<Vec<DataSource>>> {
    let mut sources = Vec::with_capacity(lengths.len());
    for (direction, [name_length, description_length]) in directions(first).zip(lengths) {
        let mut name = vec![0; name_length + 1];
        let mut description = vec![0; description_length + 1];
        let (mut actual_name, mut actual_description) = (0, 0);
        // SAFETY: the environment is live, and the buffers have the capacities passed along.
        let ret = unsafe {
            environment.manager().SQLDataSourcesW(
                environment.raw(),
                direction,
                name.as_mut_ptr(),
                name.len() as SQLSMALLINT,
                &mut actual_name,
                description.as_mut_ptr(),
                description.len() as SQLSMALLINT,
                &mut actual_description,
            )
        };
        if ret == SQL_NO_DATA {
            return Ok(None);
        }
        if !SQL_SUCCEEDED(ret) {
            return Err(environment.error("'SQLDataSourcesW' failed", ret));
        }
        if actual_name as usize != *name_length
            || actual_description as usize != *description_length
        {
            return Ok(None);
        }
        sources.push(DataSource {
            name: narrow(&name[..*name_length]),
            description: narrow(&description[..*description_length]),
            kind,
        });
    }
    Ok(Some(sources))
}
