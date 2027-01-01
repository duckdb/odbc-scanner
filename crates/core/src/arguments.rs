//! Function parameters and the arguments bound to them.

use duckdb_neo::{
    DuckDBType, Error, FromValue, Result, ToValue,
    bind_arguments::{BindArgument, BindArguments},
    error::DuckDBError,
    logical_type::{LogicalType, LogicalTypeID},
    signature::{FunctionParameter, FunctionParameterKind},
    types::Any,
    value::Value,
};

/// A named parameter that is NULL when the caller omits it.
pub fn optional<T: DuckDBType + ToValue + 'static>(name: &str) -> FunctionParameter {
    FunctionParameter::with_default(name, None::<T>).kind(FunctionParameterKind::Named)
}

/// Like [`optional`], for arguments of any type.
pub fn optional_any(name: &str) -> FunctionParameter {
    FunctionParameter::new::<Any>(name)
        .default_value(None::<String>)
        .kind(FunctionParameterKind::Named)
}

/// A required parameter without a name for callers.
pub fn positional<T: DuckDBType>(name: &str) -> FunctionParameter {
    FunctionParameter::new::<T>(name).kind(FunctionParameterKind::PositionalOnly)
}

/// The constant passed for the parameter at `index`.
pub fn constant(arguments: &BindArguments<'_>, index: usize) -> Result<Value> {
    constant_value(&arguments.arg(index)?)
}

/// The constant passed for a typed parameter, or `None` when it was omitted or is NULL.
pub fn named<T: FromValue>(arguments: &BindArguments<'_>, name: &str) -> Result<Option<T>> {
    match arguments.arg_by_name(name)? {
        Some(argument) => constant_value(&argument)?.get(),
        None => Ok(None),
    }
}

/// The constant passed for an [`optional_any`] parameter, or `None` when it was omitted.
/// An explicit NULL keeps its own type, which tells it from the default.
pub fn named_any(arguments: &BindArguments<'_>, name: &str) -> Result<Option<Value>> {
    let Some(argument) = arguments.arg_by_name(name)? else {
        return Ok(None);
    };
    let value = constant_value(&argument)?;
    let omitted = value.is_null()? && value.logical_type()?.id()? != LogicalTypeID::SqlNull;
    Ok((!omitted).then_some(value))
}

fn constant_value(argument: &BindArgument<'_>) -> Result<Value> {
    argument
        .value()?
        .ok_or_else(|| Error::invalid_input(format!("Argument {} is not a constant", argument.index())))
}

/// The id of a type. A TUPLE is an unnamed STRUCT and handled like one.
pub fn type_id(logical_type: &LogicalType) -> Result<LogicalTypeID> {
    Ok(match logical_type.id()? {
        LogicalTypeID::Tuple => LogicalTypeID::Struct,
        id => id,
    })
}

/// Reports an error of a bind callback the way DuckDB reports its own.
pub fn binder_error(error: Error) -> Error {
    Error {
        code: DuckDBError::QueryBinder,
        message: error.message,
    }
}
