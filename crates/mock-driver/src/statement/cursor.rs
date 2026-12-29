use odbc_defs::*;

use crate::{
    script::{Column, Diagnostic, Parts, Rows},
    value::Value,
};

pub struct Cursor {
    pub columns: Vec<Column>,
    pub rows: Vec<Rows>,
    pub parts: Parts,
    /// The current row from 1, 0 before the first.
    pub row: u64,
    pub reading: Option<Reading>,
}

/// The progress of reading one column in parts.
pub struct Reading {
    pub column: SQLUSMALLINT,
    pub c_type: SQLSMALLINT,
    pub offset: usize,
    pub finished: bool,
}

impl Cursor {
    pub const fn new(columns: Vec<Column>, rows: Vec<Rows>, parts: Parts) -> Self {
        Self {
            columns,
            rows,
            parts,
            row: 0,
            reading: None,
        }
    }

    pub fn row_values(&self) -> Option<&[Value]> {
        let mut index = self.row.checked_sub(1)?;
        for rows in &self.rows {
            if index < rows.count {
                return Some(&rows.values);
            }
            index -= rows.count;
        }
        None
    }

    pub fn value(&self, column: SQLUSMALLINT) -> Result<Value, Diagnostic> {
        let values = self.row_values().ok_or_else(Diagnostic::invalid_cursor)?;
        match usize::from(column).checked_sub(1).and_then(|index| values.get(index)) {
            Some(Value::RowNumber) => Ok(Value::Number(self.row.to_string())),
            Some(value) => Ok(value.clone()),
            None => Err(Diagnostic::invalid_index()),
        }
    }

    pub fn sql_type(&self, column: SQLUSMALLINT) -> SQLSMALLINT {
        let column = usize::from(column)
            .checked_sub(1)
            .and_then(|index| self.columns.get(index));
        column.map_or(SQL_UNKNOWN_TYPE, |column| column.data_type.code)
    }

    /// The progress of reading a column, which starts over when another column or type was read in between.
    pub fn reading(&mut self, column: SQLUSMALLINT, c_type: SQLSMALLINT) -> &mut Reading {
        self.reading
            .take_if(|reading| reading.column != column || reading.c_type != c_type);
        self.reading.get_or_insert(Reading {
            column,
            c_type,
            offset: 0,
            finished: false,
        })
    }
}
