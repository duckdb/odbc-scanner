//! Statement parameters: DuckDB values in the form ODBC drivers take them.

mod column;
mod value;

use std::mem::{Discriminant, discriminant};

use duckdb_neo::{Error, Result, logical_type::LogicalTypeID, value::Value};
use odbc_defs::*;

pub use self::column::column_params;
use self::value::ParamValue;
use crate::{arguments::type_id, odbc::Statement, quirks::Quirks};

struct Slot {
    value: ParamValue,
    /// The SQL type the driver expects.
    expected: SQLSMALLINT,
    /// The size of the value, or `SQL_NULL_DATA`. The driver reads it on execution.
    indicator: SQLLEN,
}

impl Slot {
    fn new(value: ParamValue) -> Self {
        Self {
            value,
            expected: SQL_PARAM_TYPE_UNKNOWN,
            indicator: 0,
        }
    }

    fn take(&mut self) -> ParamValue {
        std::mem::replace(&mut self.value, ParamValue::Null)
    }
}

type Shape = (Discriminant<ParamValue>, SQLSMALLINT);

/// The parameters of a statement. The driver reads the bound ones from here when the statement is executed, so the set
/// must live, and stay unchanged but for [`ParamSet::set`], until they are bound again.
#[derive(Default)]
pub struct ParamSet {
    slots: Vec<Slot>,
    /// How each slot was last bound to the prepared statement. Empty when nothing is bound.
    bound: Vec<Option<Shape>>,
}

impl ParamSet {
    pub fn new(values: impl IntoIterator<Item = ParamValue>) -> Self {
        Self {
            slots: values.into_iter().map(Slot::new).collect(),
            bound: Vec::new(),
        }
    }

    /// The parameters in the fields of a STRUCT.
    pub fn from_struct(fields: &Value, quirks: &Quirks) -> Result<Self> {
        if fields.is_null()? {
            return Err(Error::invalid_input(
                "Cannot extract parameters from STRUCT: specified STRUCT is NULL",
            ));
        }
        if type_id(&fields.logical_type()?)? != LogicalTypeID::Struct {
            return Err(Error::invalid_input(
                "Cannot extract parameters from STRUCT: specified value is not STRUCT",
            ));
        }

        let values = fields.children()?;
        let values = values.iter().enumerate();
        let values: Vec<_> = values
            .map(|(index, value)| ParamValue::from_value(value, index, quirks))
            .collect::<Result<_>>()?;
        Ok(Self::new(values))
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Changes the number of parameters. What was bound has to be bound again.
    pub fn resize(&mut self, len: usize) {
        self.slots.resize_with(len, || Slot::new(ParamValue::Null));
        self.forget_bindings();
    }

    /// To be called when another statement is prepared.
    pub fn forget_bindings(&mut self) {
        self.bound.clear();
    }

    pub fn set(&mut self, index: usize, value: ParamValue) {
        self.slots[index] = Slot::new(value);
    }

    pub fn take(&mut self, index: usize) -> ParamValue {
        self.slots[index].take()
    }

    /// Asks the driver for the types it expects, see [`Self::expect_types`].
    pub fn described(mut self, statement: &Statement, quirks: &Quirks, query: &str) -> Result<Self> {
        self.expect_types(&expected_types(statement, query)?, quirks, query)?;
        Ok(self)
    }

    /// Tells what SQL types the driver expects, and converts values that drivers are known to mishandle for them.
    pub fn expect_types(&mut self, expected: &[SQLSMALLINT], quirks: &Quirks, query: &str) -> Result<()> {
        if expected.len() != self.slots.len() {
            return Err(Error::invalid_input(format!(
                "Incorrect number of parameters specified, query: '{query}', expected: {}, actual: {}",
                expected.len(),
                self.slots.len()
            )));
        }
        for (slot, expected) in self.slots.iter_mut().zip(expected) {
            slot.value = slot.take().prepare_for(*expected, quirks);
            slot.expected = *expected;
        }
        Ok(())
    }

    /// Binds the parameters to the prepared statement. Values that the driver finds at their old address are not bound
    /// again: some drivers lose rows when every row is bound.
    ///
    /// # Safety
    /// The set must live, and not be resized, for as long as the statement is executed with these bindings.
    pub unsafe fn bind(&mut self, statement: &Statement, quirks: &Quirks, query: &str) -> Result<()> {
        if self.slots.is_empty() {
            return Ok(());
        }
        if self.bound.len() != self.slots.len() {
            // Preparing a statement keeps the bindings of the previous one, which can have more parameters.
            statement.reset_parameters().map_err(|_| {
                Error::invalid_input(format!(
                    "'SQLFreeStmt' SQL_RESET_PARAMS failed, diagnostics: '{}'",
                    statement.diagnostics()
                ))
            })?;
            self.bound = vec![None; self.slots.len()];
        }

        for (index, (slot, bound)) in self.slots.iter_mut().zip(&mut self.bound).enumerate() {
            slot.indicator = match &slot.value {
                ParamValue::Null => SQL_NULL_DATA,
                value => value.byte_len() as SQLLEN,
            };
            let shape = (discriminant(&slot.value), slot.expected);
            if *bound == Some(shape) && slot.value.is_inline() {
                continue;
            }

            let parameter = index + 1;
            let binding = slot.value.binding(slot.expected, quirks);
            let sql_type = binding.sql_type;
            // SAFETY: the binding points into the slot, which the caller keeps alive and in place.
            unsafe { statement.bind_parameter(parameter as SQLUSMALLINT, binding, &raw mut slot.indicator) }.map_err(
                |ret| {
                    let bound = slot.value.describe(sql_type);
                    statement.error(
                        format!("'SQLBindParameter' {bound} index: {parameter}, query: '{query}'"),
                        ret,
                    )
                },
            )?;
            *bound = Some(shape);
        }
        Ok(())
    }
}

/// The SQL types the driver expects for the parameters of a prepared statement.
pub fn expected_types(statement: &Statement, query: &str) -> Result<Vec<SQLSMALLINT>> {
    let count = statement
        .parameter_count()
        .map_err(|ret| statement.error(format!("'SQLNumParams' failed, query: '{query}'"), ret))?;
    Ok((1..=count.max(0) as SQLUSMALLINT)
        // Describing parameters is optional for drivers.
        .map(|parameter| statement.parameter_type(parameter).unwrap_or(SQL_UNKNOWN_TYPE))
        .collect())
}
