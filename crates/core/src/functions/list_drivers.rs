//! `odbc_list_drivers`: the drivers registered with the driver manager.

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
    types::Map,
};
use odbc_defs::*;

use super::{CATEGORY, Listing};
use crate::{
    odbc::{Environment, wide::narrow},
    text::trim,
};

struct ListDrivers;

type Attributes = Map<String, String>;

pub fn register<C: FunctionRegistrar>(link: &C) -> Result<()> {
    let documentation = FunctionDocumentationBuilder::new()
        .description("Lists the ODBC drivers that are registered in the system.")
        .add_example("", "FROM odbc_list_drivers()")
        .add_category(CATEGORY);
    let signature = SignatureBuilder::new().documentation(documentation);
    TableFunctionBuilder::new("odbc_list_drivers", signature, ListDrivers).register(link)
}

struct Driver {
    description: String,
    attributes: Vec<(String, String)>,
}

impl TableFunctionCallbacks for ListDrivers {
    type BindData = ();
    type GlobalState = Mutex<Listing<Driver>>;
    type LocalState = ();

    fn bind(&self, context: &Context, input: TableBindInput<'_>) -> Result<()> {
        input.add_result_column("description", &String::logical_type(context)?)?;
        input.add_result_column("attributes", &Attributes::logical_type(context)?)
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
        let drivers = Listing::next_chunk(input.global_state()?, output.capacity()?, read_drivers)?;

        let mut descriptions = output.get_vector_at_mut::<String>(0)?;
        descriptions.set_size(drivers.len())?;
        let mut writer = descriptions.writer()?;
        for (row, driver) in drivers.iter().enumerate() {
            writer.set(row, &driver.description)?;
        }

        let mut attributes = output.get_vector_at_mut::<Attributes>(1)?;
        attributes.set_size(drivers.len())?;
        attributes.set_child_size(drivers.iter().map(|driver| driver.attributes.len()).sum())?;
        let mut writer = attributes.map_writer()?;
        for (row, driver) in drivers.iter().enumerate() {
            let entries = driver.attributes.iter();
            let entries: Vec<_> = entries
                .map(|(name, value)| (name.as_str(), Some(value.as_str())))
                .collect();
            writer.set_entries(row, entries)?;
        }
        Ok(DataSourceResult::Implicit)
    }
}

/// Reads all drivers. The list can change between reading the lengths and the texts.
fn read_drivers() -> Result<Vec<Driver>> {
    const ATTEMPTS: usize = 4;
    let environment = Environment::new()?;
    for _ in 0..ATTEMPTS {
        let lengths = read_lengths(&environment)?;
        if let Some(drivers) = read_texts(&environment, &lengths)? {
            return Ok(drivers);
        }
    }
    Err(Error::invalid_input(format!(
        "'odbc_list_drivers' error: unable to read drivers list due to drivers/descriptions/attributes size mismatch \
         that can be caused by concurrent modifications of the registered drivers, attempts: {ATTEMPTS}"
    )))
}

fn read_lengths(environment: &Environment) -> Result<Vec<[usize; 2]>> {
    let mut lengths = Vec::new();
    loop {
        let (mut description, mut attributes) = (-1, -1);
        // SAFETY: the environment is live, and only lengths are requested.
        let ret = unsafe {
            environment.manager().SQLDriversW(
                environment.raw(),
                SQL_FETCH_NEXT as SQLUSMALLINT,
                null_mut(),
                0,
                &mut description,
                null_mut(),
                0,
                &mut attributes,
            )
        };
        if ret == SQL_NO_DATA {
            return Ok(lengths);
        }
        let (Ok(description), Ok(attributes)) =
            (usize::try_from(description), usize::try_from(attributes))
        else {
            return Err(environment.error("'SQLDriversW' length failed", ret));
        };
        lengths.push([description, attributes]);
    }
}

/// Reads as many drivers as there are lengths. Returns `None` when they do not match.
fn read_texts(environment: &Environment, lengths: &[[usize; 2]]) -> Result<Option<Vec<Driver>>> {
    let mut drivers = Vec::with_capacity(lengths.len());
    for (index, [description_length, attributes_length]) in lengths.iter().enumerate() {
        let direction = if index == 0 {
            SQL_FETCH_FIRST
        } else {
            SQL_FETCH_NEXT
        };
        let mut description = vec![0; description_length + 1];
        let mut attributes = vec![0; attributes_length + 1];
        let (mut actual_description, mut actual_attributes) = (0, 0);
        // SAFETY: the environment is live, and the buffers have the capacities passed along.
        let ret = unsafe {
            environment.manager().SQLDriversW(
                environment.raw(),
                direction as SQLUSMALLINT,
                description.as_mut_ptr(),
                description.len() as SQLSMALLINT,
                &mut actual_description,
                attributes.as_mut_ptr(),
                attributes.len() as SQLSMALLINT,
                &mut actual_attributes,
            )
        };
        if ret == SQL_NO_DATA {
            return Ok(None);
        }
        if !SQL_SUCCEEDED(ret) {
            return Err(environment.error("'SQLDriversW' failed", ret));
        }
        if actual_description as usize != *description_length
            || actual_attributes as usize != *attributes_length
        {
            return Ok(None);
        }
        drivers.push(Driver {
            description: narrow(&description[..*description_length]),
            attributes: parse_attributes(&narrow(&attributes[..*attributes_length])),
        });
    }
    Ok(Some(drivers))
}

/// Splits a list of `name=value` strings that each end with a NUL.
fn parse_attributes(text: &str) -> Vec<(String, String)> {
    const MISSING: &str = "INVALID_STRING";
    if text.len() < 3 {
        return Vec::new();
    }
    let entries = text.split('\0').map(trim).filter(|entry| !entry.is_empty());
    entries
        .map(|entry| {
            let mut parts = entry.split('=').map(trim).filter(|part| !part.is_empty());
            let mut part = || parts.next().unwrap_or(MISSING).to_owned();
            (part(), part())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_attributes() {
        let parse = |text| -> Vec<String> {
            let attributes = parse_attributes(text);
            attributes
                .iter()
                .map(|(name, value)| format!("{name}:{value}"))
                .collect()
        };
        assert_eq!(
            parse("Driver=/lib/a.so\0Setup = b \0\0"),
            ["Driver:/lib/a.so", "Setup:b"]
        );
        assert_eq!(parse("Driver\0"), ["Driver:INVALID_STRING"]);
        assert_eq!(
            parse("=\0x"),
            ["INVALID_STRING:INVALID_STRING", "x:INVALID_STRING"]
        );
        assert!(parse("\0\0").is_empty());
    }
}
