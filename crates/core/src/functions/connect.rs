//! `odbc_connect`: opens a connection and returns its id.

use duckdb_neo::{
    DuckDBType, Error, Result,
    connection::{Context, FunctionRegistrar},
    data_chunk::VectorCollection,
    logical_type::LogicalTypeID,
    scalar::{
        ScalarBindCallbacks, ScalarBindInput, ScalarCallbacks, ScalarExecInput,
        ScalarFunctionBuilder,
    },
    signature::{FunctionDocumentationBuilder, FunctionParameter, SignatureBuilder},
    types::Any,
    vector::{Unknown, Vector},
};

use super::{CATEGORY, first_row, with_side_effects};
use crate::{
    arguments::{binder_error, type_id},
    connection::{Connection, ConnectionAttribute, Lease, verify_external_access},
};

struct Connect;

pub fn register<C: FunctionRegistrar>(link: &C) -> Result<()> {
    let documentation = FunctionDocumentationBuilder::new()
        .description(
            "Opens an ODBC connection and returns its id. Takes a connection string, then an access token or a user \
             name and a password, then a map of connection attributes, all but the first optional.",
        )
        .add_example("", "odbc_connect('Driver={Oracle Driver};DBQ=//127.0.0.1:1521/XE;UID=scott;PWD=tiger;')")
        .add_category(CATEGORY);
    let signature = SignatureBuilder::new()
        .param(FunctionParameter::vararg::<Any>("args"))
        .return_type(i64::logical_type(link)?)
        .documentation(documentation);
    let function = ScalarFunctionBuilder::new("odbc_connect", signature, Connect).with_bind();
    with_side_effects(function).register(link)
}

impl ScalarBindCallbacks for Connect {
    fn bind(&self, context: &Context, _input: ScalarBindInput<'_>) -> Result<()> {
        verify_external_access(context).map_err(binder_error)
    }
}

impl ScalarCallbacks for Connect {
    type BindData = ();
    type InitData = ();

    /// Opens one connection, for the first row, and returns NULL for the others.
    fn exec(
        &self,
        _context: &Context,
        _input: ScalarExecInput<'_, Self>,
        _init_data: Option<&mut ()>,
        arguments: &mut VectorCollection,
        output: Vector<'_, Unknown>,
    ) -> Result<()> {
        let id = Lease::new(open(arguments)?).id();

        let mut output = output.cast::<i64>()?;
        output.set_size(arguments.row_count()?)?;
        let mut writer = output.writer()?;
        writer.fill_null()?;
        writer.set(0, &id)
    }
}

fn open(arguments: &mut VectorCollection) -> Result<Connection> {
    let count = arguments.col_count();
    let attributes = connection_attributes(arguments)?;
    let text_count = count - usize::from(attributes.is_some());
    if !(1..=3).contains(&text_count) {
        return Err(Error::invalid_input(format!(
            "'odbc_connect' error: invalid number of arguments specified, count: {count}, supported signatures:'n \
             odbc_connect(conn_string VARCHAR, [conn_attributes MAP(INTEGER -> BIGINT)]),\n \
             odbc_connect(conn_string VARCHAR, access_token VARCHAR, [conn_attributes MAP(INTEGER -> BIGINT)]),\n \
             odbc_connect(conn_string VARCHAR, username VARCHAR, password VARCHAR), [conn_attributes MAP(INTEGER -> \
             BIGINT)])"
        )));
    }

    let mut url: String =
        first_row(arguments, 0)?.ok_or_else(|| null_argument("connection string"))?;
    let mut access_token = String::new();
    match text_count {
        2 => access_token = first_row(arguments, 1)?.unwrap_or_default(),
        3 => {
            let username: String =
                first_row(arguments, 1)?.ok_or_else(|| null_argument("username"))?;
            let password: String =
                first_row(arguments, 2)?.ok_or_else(|| null_argument("password"))?;
            url = with_credentials(url, &username, &password)?;
        }
        _ => {}
    }
    Connection::open(&url, &access_token, &attributes.unwrap_or_default())
}

fn null_argument(name: &str) -> Error {
    Error::invalid_input(format!(
        "'odbc_connect' error: specified {name} argument must be not NULL"
    ))
}

fn with_credentials(mut url: String, username: &str, password: &str) -> Result<String> {
    let upper = url.to_ascii_uppercase();
    for (key, name) in [("UID", "username"), ("PWD", "password")] {
        if upper.contains(key) {
            return Err(Error::invalid_input(format!(
                "'odbc_connect' error: {name} ({key}) cannot be specified in both connection string and a separate \
                 argument"
            )));
        }
    }
    if !url.ends_with(';') {
        url.push(';');
    }
    Ok(format!("{url}UID={username};PWD={password};"))
}

/// The attributes in the last argument, or `None` when that is not a MAP.
fn connection_attributes(
    arguments: &mut VectorCollection,
) -> Result<Option<Vec<ConnectionAttribute>>> {
    let count = arguments.col_count();
    if count <= 1 {
        return Ok(None);
    }
    let vector = arguments.get_untyped_vector_at(count - 1)?;
    if vector.logical_type().id()? != LogicalTypeID::Map {
        return Ok(None);
    }

    let map = vector.get_value_slow(0)?;
    let (key_type, value_type) = entry_types(vector)?;
    if key_type != LogicalTypeID::Integer {
        return Err(Error::invalid_input(
            "'odbc_connect' error: specified connection attribute map keys must be INTEGER",
        ));
    }
    if !matches!(value_type, LogicalTypeID::Integer | LogicalTypeID::BigInt) {
        return Err(Error::invalid_input(
            "'odbc_connect' error: specified connection attribute map values must be INTEGER or BIGINT",
        ));
    }

    let null_entry = || {
        Error::invalid_input(
            "'odbc_connect' error: specified connection attribute map entries must not be NULL",
        )
    };
    if map.is_null()? {
        return Err(null_entry());
    }
    let attributes = map.children()?;
    let attributes = attributes.as_chunks::<2>().0.iter().map(|[key, value]| {
        let value = if value_type == LogicalTypeID::Integer {
            value.get::<i32>()?.map(i64::from)
        } else {
            value.get::<i64>()?
        };
        Ok(ConnectionAttribute {
            key: key.get()?.ok_or_else(null_entry)?,
            value: value.ok_or_else(null_entry)?,
        })
    });
    attributes.collect::<Result<_>>().map(Some)
}

/// The types of the keys and values of a MAP vector.
fn entry_types(map: &Vector<'_, Unknown>) -> Result<(LogicalTypeID, LogicalTypeID)> {
    let missing = || Error::internal("a MAP vector has no keys and values");
    let entries = map
        .children()
        .ok_or_else(missing)?
        .get_untyped_vector_at(0)?;
    let fields = entries.children().ok_or_else(missing)?;
    Ok((
        type_id(fields.get_untyped_vector_at(0)?.logical_type())?,
        type_id(fields.get_untyped_vector_at(1)?.logical_type())?,
    ))
}
