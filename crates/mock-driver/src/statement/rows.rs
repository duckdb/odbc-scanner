//! The result sets that the driver makes itself.

use odbc_defs::*;

use super::binding::Argument;
use crate::{
    journal::Entry,
    names::{c_type_name, sql_type_name},
    script::{Column, DataType, Rows},
    value::Value,
};

pub fn binding_columns() -> Vec<Column> {
    vec![
        Column::new("parameter", DataType::new(SQL_INTEGER, 10, 0)),
        Column::new("c_type", DataType::new(SQL_VARCHAR, 30, 0)),
        Column::new("sql_type", DataType::new(SQL_VARCHAR, 30, 0)),
        Column::new("column_size", DataType::new(SQL_BIGINT, 19, 0)),
        Column::new("decimal_digits", DataType::new(SQL_INTEGER, 10, 0)),
        Column::new("indicator", DataType::new(SQL_BIGINT, 19, 0)),
        Column::new("value", DataType::new(SQL_WLONGVARCHAR, 0, 0)),
    ]
}

pub fn binding_row(argument: &Argument) -> Rows {
    let Argument {
        number,
        parameter,
        value,
    } = argument;
    // SAFETY: executing has checked that the indicator is null or valid.
    let indicator = unsafe { parameter.target.indicator.as_ref() };
    Rows {
        count: 1,
        values: vec![
            Value::Number(number.to_string()),
            Value::Text(c_type_name(parameter.c_type)),
            Value::Text(sql_type_name(parameter.sql_type)),
            Value::Number(parameter.column_size.to_string()),
            Value::Number(parameter.decimal_digits.to_string()),
            indicator.map_or(Value::Null, |indicator| Value::Number(indicator.to_string())),
            value.text().map_or(Value::Null, Value::Text),
        ],
    }
}

pub fn journal_columns() -> Vec<Column> {
    vec![
        Column::new("seq", DataType::new(SQL_INTEGER, 10, 0)),
        Column::new("call", DataType::new(SQL_VARCHAR, 30, 0)),
        Column::new("detail", DataType::new(SQL_WLONGVARCHAR, 0, 0)),
        Column::new("parameters", DataType::new(SQL_WLONGVARCHAR, 0, 0)),
    ]
}

pub fn journal_row(entry: Entry) -> Rows {
    Rows {
        count: 1,
        values: vec![
            Value::RowNumber,
            Value::Text(entry.call.to_owned()),
            Value::Text(entry.detail),
            entry.parameters.map_or(Value::Null, Value::Text),
        ],
    }
}
