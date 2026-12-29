//! Statements: preparing, executing and reading results.

mod binding;
mod cursor;
mod interruption;
mod prepared;
mod rows;

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use odbc_defs::*;

pub use self::binding::{BoundParameter, Target};
use self::{
    binding::{Argument, BoundColumn, byte_length, write_indicator},
    cursor::Cursor,
    interruption::Interruption,
    prepared::{Action, Prepared},
    rows::{binding_row, journal_row},
};
use crate::{
    buffer::write_value,
    connection::{Adjustment, Connection, apply_rules},
    descriptor::{Descriptor, Role},
    handle::{Completion, Failure, Header, OdbcHandle, Outcome, lock},
    journal::Entry,
    names::{c_type_name, descriptor_field_name, free_statement_option_name, is_c_type, sql_type_name},
    script::{Behaviour, Call, Column, Command, DataType, Diagnostic, Function, Parts, Rows},
    value::Layout,
};

#[repr(C)]
pub struct Statement {
    header: Header,
    connection: Arc<Connection>,
    state: Mutex<State>,
    interruption: Interruption,
    descriptors: [Descriptor; 4],
}

// SAFETY: the header is the first field of a `repr(C)` struct.
unsafe impl OdbcHandle for Statement {
    const TAG: u32 = 0x4d4f_4b03;

    fn header(&self) -> &Header {
        &self.header
    }
}

#[derive(Default)]
struct State {
    prepared: Option<Prepared>,
    cursor: Option<Cursor>,
    /// Set after execution, until the cursor is closed.
    executed_columns: Option<Vec<Column>>,
    row_count: SQLLEN,
    columns: BTreeMap<SQLUSMALLINT, BoundColumn>,
    parameters: BTreeMap<SQLUSMALLINT, BoundParameter>,
    attributes: BTreeMap<SQLINTEGER, SQLULEN>,
}

impl State {
    /// Reads the parameters that are bound to a statement with `count` markers.
    fn arguments(&self, count: usize) -> Result<Vec<Argument>, Diagnostic> {
        let numbers = (1..=SQLUSMALLINT::MAX).take(count);
        numbers
            .map(|number| {
                let parameter = *self.parameters.get(&number).ok_or_else(|| {
                    let message = format!("[Mock] COUNT field incorrect, parameter {number} is not bound");
                    Diagnostic::new("07002", message)
                })?;
                // SAFETY: the application keeps bound buffers valid until execution.
                let value = unsafe { parameter.read() }?;
                Ok(Argument {
                    number,
                    parameter,
                    value,
                })
            })
            .collect()
    }

    /// Makes the result of a statement available that was executed with success.
    fn show_result(
        &mut self,
        behaviour: Behaviour,
        prepared_columns: Vec<Column>,
        arguments: &[Argument],
        adjustment: Adjustment,
    ) -> Completion {
        let columns = behaviour.executed_columns.unwrap_or(prepared_columns);
        let rows = if behaviour.returns_bindings {
            arguments.iter().map(binding_row).collect()
        } else {
            behaviour.rows
        };
        self.row_count = if columns.is_empty() {
            SQLLEN::try_from(behaviour.row_count.unwrap_or(0)).unwrap_or(-1)
        } else {
            -1
        };
        self.executed_columns = Some(columns.clone());

        if behaviour.no_data {
            return Completion::NoData;
        }
        self.cursor = (!columns.is_empty()).then(|| Cursor::new(columns, rows, behaviour.parts));
        Completion::Success(adjustment.warnings)
    }
}

impl Statement {
    /// Creates a statement at a fixed address, which its descriptors refer to.
    pub fn new(connection: Arc<Connection>) -> Box<Self> {
        let mut statement = Box::new(Self {
            header: Header::new::<Self>(),
            connection,
            state: Mutex::default(),
            interruption: Interruption::default(),
            descriptors: [Role::AppRow, Role::AppParameter, Role::Row, Role::Parameter].map(Descriptor::new),
        });
        let address: *const Self = &raw const *statement;
        for descriptor in &mut statement.descriptors {
            descriptor.attach(address);
        }
        statement
    }

    /// Checks the rules of the prepared text and of the connection.
    fn check(&self, state: &State, call: &Call) -> Result<Adjustment, Failure> {
        let Some(prepared) = &state.prepared else {
            return self.connection.apply_rules(call);
        };
        if prepared.is_administrative() {
            return Ok(Adjustment::default());
        }

        let mut adjustment = apply_rules(prepared.rules(), call)?;
        let general = self.connection.apply_rules(call)?;
        adjustment.warnings.extend(general.warnings);
        adjustment.length = adjustment.length.or(general.length);
        Ok(adjustment)
    }

    fn complete(&self, state: &State, call: &Call) -> Outcome {
        self.check(state, call)
            .map(|adjustment| Completion::Success(adjustment.warnings))
    }

    fn record(&self, state: &State, call: &'static str, detail: impl FnOnce() -> String) {
        if !state.prepared.as_ref().is_some_and(Prepared::is_administrative) {
            self.connection.journal.record(call, detail());
        }
    }

    pub fn prepare(&self, text: &str) -> Outcome {
        let mut state = lock(&self.state);
        if state.cursor.is_some() {
            return Err(Diagnostic::invalid_cursor().into());
        }
        state.prepared = None;
        state.executed_columns = None;
        state.prepared = Some(Prepared::new(&self.connection, text)?);
        self.record(&state, "SQLPrepare", || text.to_owned());
        let outcome = self.complete(&state, &Call::new(Function::Prepare));
        if outcome.is_err() {
            state.prepared = None;
        }
        outcome
    }

    /// Executes a text at once, which differs from preparing it only in how it is recorded.
    pub fn execute_directly(&self, text: &str) -> Outcome {
        let mut state = lock(&self.state);
        state.prepared = Some(Prepared::new(&self.connection, text)?);
        self.run(&mut state, Function::ExecDirect)
    }

    pub fn execute(&self) -> Outcome {
        self.run(&mut lock(&self.state), Function::Execute)
    }

    fn run(&self, state: &mut State, function: Function) -> Outcome {
        let Some(prepared) = &state.prepared else {
            return Err(Diagnostic::function_sequence().into());
        };
        if state.cursor.is_some() {
            return Err(Diagnostic::invalid_cursor().into());
        }

        let arguments = state.arguments(prepared.parameter_count)?;
        let behaviour = match &prepared.action {
            Action::Behave(behaviour) => behaviour.clone(),
            Action::Administer(command) => {
                let rows = self.administer(command);
                state.row_count = 0;
                state.executed_columns = Some(prepared.columns());
                state.cursor = rows.map(|rows| Cursor::new(prepared.columns(), rows, Parts::Known));
                return Ok(Completion::success());
            }
        };

        let literals: Vec<String> = arguments.iter().map(|argument| argument.value.literal()).collect();
        self.connection.journal.push(Entry {
            call: function.name(),
            detail: prepared.text.clone(),
            parameters: (!literals.is_empty()).then(|| literals.join(", ")),
        });
        if behaviour
            .sleep
            .is_some_and(|duration| !self.interruption.sleep(duration))
        {
            return Err(Diagnostic::new("HY008", "[Mock] Operation canceled").into());
        }
        let adjustment = self.check(state, &Call::new(function))?;

        let columns = prepared.columns();
        Ok(state.show_result(behaviour, columns, &arguments, adjustment))
    }

    /// Carries out a command for the driver itself, the journal returns rows.
    fn administer(&self, command: &Command) -> Option<Vec<Rows>> {
        match command {
            Command::Journal => {
                return Some(self.connection.journal.entries().into_iter().map(journal_row).collect());
            }
            Command::ClearJournal => self.connection.journal.clear(),
            Command::Define(target, behaviour) => self.connection.define(target, behaviour),
            Command::Undefine => self.connection.undefine(),
            Command::Behave(_) => {}
        }
        None
    }

    /// Wakes up the statement if it sleeps, and tells whether it did.
    pub fn interrupt(&self) -> bool {
        self.interruption.cancel()
    }

    /// Safe to call while another thread executes the statement.
    pub fn cancel(&self) -> SQLRETURN {
        match self.connection.apply_rules(&Call::new(Function::Cancel)) {
            Err(_) => SQL_ERROR,
            Ok(_) => {
                let interrupted = self.interrupt();
                let detail = if interrupted { "interrupted" } else { "idle" };
                self.connection.journal.record("SQLCancel", detail);
                SQL_SUCCESS
            }
        }
    }

    pub fn free(&self, option: SQLUSMALLINT) -> Outcome {
        let mut state = lock(&self.state);
        self.record(&state, "SQLFreeStmt", || free_statement_option_name(option));
        let completion = self.complete(&state, &Call::new(Function::FreeStmt).argument(option))?;
        match option {
            SQL_CLOSE => {
                state.cursor = None;
                state.executed_columns = None;
            }
            SQL_UNBIND => state.columns.clear(),
            SQL_RESET_PARAMS => state.parameters.clear(),
            _ => {
                return Err(Diagnostic::unknown_attribute().into());
            }
        }
        Ok(completion)
    }

    /// The columns after execution, or those that preparing told.
    fn current_columns(state: &State) -> Result<Vec<Column>, Diagnostic> {
        match (&state.executed_columns, &state.prepared) {
            (Some(columns), _) => Ok(columns.clone()),
            (None, Some(prepared)) => Ok(prepared.columns()),
            (None, None) => Err(Diagnostic::function_sequence()),
        }
    }

    pub fn column_count(&self) -> Result<(SQLSMALLINT, Completion), Failure> {
        let state = lock(&self.state);
        let completion = self.complete(&state, &Call::new(Function::NumResultCols))?;
        let count = Self::current_columns(&state)?.len();
        let count = SQLSMALLINT::try_from(count).unwrap_or(SQLSMALLINT::MAX);
        Ok((count, completion))
    }

    pub fn column_attribute(
        &self,
        number: SQLUSMALLINT,
        field: SQLUSMALLINT,
    ) -> Result<(ColumnAttribute, Completion), Failure> {
        let state = lock(&self.state);
        let call = Call::new(Function::ColAttribute).argument(field).column(number);
        let completion = self.complete(&state, &call)?;
        let columns = Self::current_columns(&state)?;
        let field = field.cast_signed();
        if field == SQL_DESC_COUNT {
            let count = byte_length(columns.len());
            return Ok((ColumnAttribute::Number(count), completion));
        }

        let column = usize::from(number).checked_sub(1).and_then(|index| columns.get(index));
        let Column {
            name,
            data_type,
            type_name,
            verbose_type,
            unsigned,
        } = column.ok_or_else(Diagnostic::invalid_index)?;
        let number = |number: i64| ColumnAttribute::Number(SQLLEN::try_from(number).unwrap_or(0));
        let attribute = match field {
            SQL_DESC_NAME | SQL_DESC_LABEL | SQL_DESC_BASE_COLUMN_NAME => ColumnAttribute::Text(name.clone()),
            SQL_DESC_TYPE_NAME | SQL_DESC_LOCAL_TYPE_NAME => ColumnAttribute::Text(type_name.clone()),
            SQL_DESC_TYPE => number((*verbose_type).into()),
            SQL_DESC_CONCISE_TYPE => number(data_type.code.into()),
            SQL_DESC_UNSIGNED => number((*unsigned).into()),
            SQL_DESC_PRECISION | SQL_DESC_LENGTH | SQL_DESC_DISPLAY_SIZE | SQL_DESC_OCTET_LENGTH => {
                number(data_type.precision)
            }
            SQL_DESC_SCALE => number(data_type.scale),
            SQL_DESC_NULLABLE => number(SQL_NULLABLE.into()),
            _ => {
                return Err(Diagnostic::unknown_field().into());
            }
        };
        Ok((attribute, completion))
    }

    pub fn row_count(&self) -> Result<(SQLLEN, Completion), Failure> {
        let state = lock(&self.state);
        let completion = self.complete(&state, &Call::new(Function::RowCount))?;
        if state.executed_columns.is_none() {
            return Err(Diagnostic::function_sequence().into());
        }
        Ok((state.row_count, completion))
    }

    pub fn parameter_count(&self) -> Result<(SQLSMALLINT, Completion), Failure> {
        let state = lock(&self.state);
        let completion = self.complete(&state, &Call::new(Function::NumParams))?;
        let Some(prepared) = &state.prepared else {
            return Err(Diagnostic::function_sequence().into());
        };
        let count = SQLSMALLINT::try_from(prepared.parameter_count).unwrap_or(SQLSMALLINT::MAX);
        Ok((count, completion))
    }

    pub fn describe_parameter(&self, number: SQLUSMALLINT) -> Result<(DataType, Completion), Failure> {
        let state = lock(&self.state);
        let completion = self.complete(&state, &Call::new(Function::DescribeParam).column(number))?;
        let Some(prepared) = &state.prepared else {
            return Err(Diagnostic::function_sequence().into());
        };
        let index = usize::from(number)
            .checked_sub(1)
            .filter(|index| *index < prepared.parameter_count)
            .ok_or_else(Diagnostic::invalid_index)?;
        let described = match &prepared.action {
            Action::Behave(behaviour) if !behaviour.parameters.is_empty() => {
                behaviour.parameters[index % behaviour.parameters.len()].clone()
            }
            _ => None,
        };
        let data_type = described
            .ok_or_else(|| Diagnostic::new("HYC00", "[Mock] The type of the parameter cannot be described"))?;
        Ok((data_type, completion))
    }

    pub fn bind_parameter(&self, number: SQLUSMALLINT, parameter: BoundParameter) -> Outcome {
        let mut state = lock(&self.state);
        self.record(&state, "SQLBindParameter", || {
            format!(
                "{number}: {} to {}({}, {})",
                c_type_name(parameter.c_type),
                sql_type_name(parameter.sql_type),
                parameter.column_size,
                parameter.decimal_digits
            )
        });
        let completion = self.complete(&state, &Call::new(Function::BindParameter).column(number))?;
        if number == 0 {
            return Err(Diagnostic::invalid_index().into());
        }
        if !is_c_type(parameter.c_type) || parameter.c_type == SQL_ARD_TYPE {
            return Err(Diagnostic::invalid_c_type().into());
        }
        if parameter.target.buffer_length < 0 {
            return Err(Diagnostic::invalid_length().into());
        }
        state.parameters.insert(number, parameter);
        Ok(completion)
    }

    pub fn bind_column(&self, number: SQLUSMALLINT, c_type: SQLSMALLINT, target: Target) -> Outcome {
        let mut state = lock(&self.state);
        self.record(&state, "SQLBindCol", || format!("{number}: {}", c_type_name(c_type)));
        let completion = self.complete(&state, &Call::new(Function::BindCol).column(number))?;
        if number == 0 {
            return Err(Diagnostic::invalid_index().into());
        }
        if !is_c_type(c_type) {
            return Err(Diagnostic::invalid_c_type().into());
        }
        if target.buffer_length < 0 {
            return Err(Diagnostic::invalid_length().into());
        }

        let column = state.columns.entry(number).or_default();
        if c_type != SQL_ARD_TYPE {
            column.c_type = Some(c_type);
        }
        column.target = (!target.pointer.is_null()).then_some(target);
        Ok(completion)
    }

    /// Sets a field of the application row descriptor, which unbinds the column.
    pub fn set_row_descriptor_field(&self, number: SQLUSMALLINT, field: SQLSMALLINT, value: SQLSMALLINT) -> Outcome {
        let mut state = lock(&self.state);
        self.record(&state, "SQLSetDescField", || {
            format!("{number}: {} = {value}", descriptor_field_name(field))
        });
        let call = Call::new(Function::SetDescField).argument(field).column(number);
        let completion = self.complete(&state, &call)?;
        if number == 0 {
            return Err(Diagnostic::invalid_index().into());
        }

        let column = state.columns.entry(number).or_default();
        match field {
            SQL_DESC_TYPE | SQL_DESC_CONCISE_TYPE if is_c_type(value) => column.c_type = Some(value),
            SQL_DESC_TYPE | SQL_DESC_CONCISE_TYPE => {
                return Err(Diagnostic::new("HY021", "[Mock] Inconsistent descriptor information").into());
            }
            SQL_DESC_PRECISION => column.precision = Some(value),
            SQL_DESC_SCALE => column.scale = Some(value),
            _ => {
                return Err(Diagnostic::unknown_field().into());
            }
        }
        column.target = None;
        Ok(completion)
    }

    pub fn fetch(&self) -> Outcome {
        let mut state = lock(&self.state);
        let next_row = match &state.cursor {
            Some(cursor) => cursor.row + 1,
            None => return Err(Diagnostic::invalid_cursor().into()),
        };
        let mut warnings = self.check(&state, &Call::new(Function::Fetch).row(next_row))?.warnings;
        let State { cursor, columns, .. } = &mut *state;
        let Some(cursor) = cursor else {
            return Ok(Completion::NoData);
        };
        cursor.row = next_row;
        cursor.reading = None;
        if cursor.row_values().is_none() {
            return Ok(Completion::NoData);
        }
        for (number, column) in columns {
            let Some(target) = column.target.filter(|_| usize::from(*number) <= cursor.columns.len()) else {
                continue;
            };
            let conversion = column.conversion(SQL_ARD_TYPE, cursor.sql_type(*number));
            let Some(encoded) = cursor.value(*number)?.encode(&conversion)? else {
                // SAFETY: the application keeps bound buffers valid.
                unsafe { write_indicator(target.indicator, None) }?;
                continue;
            };
            // SAFETY: as above, with the length it was bound with.
            let written = unsafe { write_value(&encoded, 0, target.pointer, target.buffer_length) }?;
            // SAFETY: as above.
            unsafe { write_indicator(target.indicator, Some(byte_length(encoded.bytes.len()))) }?;
            warnings.extend(written.truncated.then(Diagnostic::truncated_text));
            warnings.extend(encoded.warning);
        }
        Ok(Completion::Success(warnings))
    }

    /// Reads a value of the current row, or its next part.
    ///
    /// # Safety
    ///
    /// The target must be valid for writes, of its buffer length or the size of a fixed C type.
    pub unsafe fn get_data(&self, number: SQLUSMALLINT, c_type: SQLSMALLINT, target: Target) -> Outcome {
        let mut state = lock(&self.state);
        self.record(&state, "SQLGetData", || format!("{number}: {}", c_type_name(c_type)));
        let row = state.cursor.as_ref().map_or(0, |cursor| cursor.row);
        let adjustment = self.check(&state, &Call::new(Function::GetData).column(number).row(row))?;
        if !is_c_type(c_type) {
            return Err(Diagnostic::invalid_c_type().into());
        }

        let bound = state.columns.get(&number).copied().unwrap_or_default();
        let Some(cursor) = &mut state.cursor else {
            return Err(Diagnostic::invalid_cursor().into());
        };
        let value = cursor.value(number)?;
        let conversion = bound.conversion(c_type, cursor.sql_type(number));
        let parts = cursor.parts;
        let reading = cursor.reading(number, c_type);
        if reading.finished {
            return Ok(Completion::NoData);
        }

        let Some(encoded) = value.encode(&conversion)? else {
            // SAFETY: the caller guarantees the target.
            unsafe { write_indicator(target.indicator, None) }?;
            reading.finished = true;
            return Ok(Completion::Success(adjustment.warnings));
        };
        // SAFETY: as above.
        let written = unsafe { write_value(&encoded, reading.offset, target.pointer, target.buffer_length) }?;
        let remaining = encoded.bytes.len() - reading.offset;
        let length = match adjustment.length {
            Some(length) => length,
            None if written.truncated && parts == Parts::Unknown => SQL_NO_TOTAL,
            None => byte_length(remaining),
        };
        // SAFETY: as above.
        unsafe { write_indicator(target.indicator, Some(length)) }?;
        reading.finished = !written.truncated || encoded.layout == Layout::Fixed;
        if parts != Parts::Single {
            reading.offset += written.bytes;
        }

        let mut warnings: Vec<Diagnostic> = written.truncated.then(Diagnostic::truncated_text).into_iter().collect();
        warnings.extend(encoded.warning);
        warnings.extend(adjustment.warnings);
        Ok(Completion::Success(warnings))
    }

    pub fn attribute(&self, attribute: SQLINTEGER) -> Result<(SQLULEN, Completion), Failure> {
        let state = lock(&self.state);
        let completion = self.complete(&state, &Call::new(Function::GetStmtAttr).argument(attribute))?;
        let role = match attribute {
            SQL_ATTR_APP_ROW_DESC => Some(Role::AppRow),
            SQL_ATTR_APP_PARAM_DESC => Some(Role::AppParameter),
            SQL_ATTR_IMP_ROW_DESC => Some(Role::Row),
            SQL_ATTR_IMP_PARAM_DESC => Some(Role::Parameter),
            _ => None,
        };
        let value = match role {
            Some(role) => self
                .descriptors
                .iter()
                .find(|descriptor| descriptor.role() == role)
                .map_or(0, |descriptor| (&raw const *descriptor).expose_provenance()),
            None if attribute == SQL_ATTR_ROW_NUMBER => {
                let row = state.cursor.as_ref().map_or(0, |cursor| cursor.row);
                SQLULEN::try_from(row).unwrap_or(0)
            }
            None => {
                let default = SQLULEN::from(matches!(attribute, SQL_ATTR_ROW_ARRAY_SIZE | SQL_ATTR_PARAMSET_SIZE));
                state.attributes.get(&attribute).copied().unwrap_or(default)
            }
        };
        Ok((value, completion))
    }

    pub fn set_attribute(&self, attribute: SQLINTEGER, value: SQLULEN) -> Outcome {
        let is_array_size = matches!(attribute, SQL_ATTR_ROW_ARRAY_SIZE | SQL_ATTR_PARAMSET_SIZE);
        if is_array_size && value != 1 {
            return Err(Diagnostic::new("HYC00", "[Mock] Arrays are not supported").into());
        }
        lock(&self.state).attributes.insert(attribute, value);
        Ok(Completion::success())
    }
}

/// A result of `SQLColAttribute`.
pub enum ColumnAttribute {
    Text(String),
    Number(SQLLEN),
}
