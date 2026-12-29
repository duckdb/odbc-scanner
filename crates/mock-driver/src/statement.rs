//! Statements: preparing, executing and reading results.

use std::{
    collections::BTreeMap,
    sync::{Arc, Condvar, Mutex, atomic::AtomicU32},
    time::{Duration, Instant},
};

use odbc_defs::*;

use crate::{
    buffer::{read_bytes, terminated_length, write_optional, write_value},
    connection::{Adjustment, Connection, apply_rules},
    descriptor::{Descriptor, Role},
    handle::{Completion, Failure, OdbcHandle, Outcome, lock},
    journal::Entry,
    lexer::count_parameter_markers,
    names::{
        c_type_name, descriptor_field_name, free_statement_option_name, is_c_type, sql_type_name,
    },
    script::{
        self, Behaviour, Call, Column, Command, DataType, Diagnostic, Function, Parts, Rows, Rule,
    },
    value::{Conversion, Layout, Value, decode, default_c_type, fixed_size},
};

/// `SQL_NTS` as an indicator.
const TERMINATED: SQLLEN = SQL_NTS as SQLLEN;

#[repr(C)]
pub struct Statement {
    tag: AtomicU32,
    diagnostics: Mutex<Vec<Diagnostic>>,
    connection: Arc<Connection>,
    state: Mutex<State>,
    interruption: Interruption,
    descriptors: [Descriptor; 4],
}

// SAFETY: the tag is the first field of a `repr(C)` struct.
unsafe impl OdbcHandle for Statement {
    const TAG: u32 = 0x4d4f_4b03;

    fn tag(&self) -> &AtomicU32 {
        &self.tag
    }

    fn diagnostics(&self) -> &Mutex<Vec<Diagnostic>> {
        &self.diagnostics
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

struct Prepared {
    text: String,
    action: Action,
    parameter_count: usize,
}

enum Action {
    Behave(Behaviour),
    /// Commands for the driver itself, which neither the journal nor rules see.
    Administer(Command),
}

struct Cursor {
    columns: Vec<Column>,
    rows: Vec<Rows>,
    parts: Parts,
    /// The current row from 1, 0 before the first.
    row: u64,
    reading: Option<Reading>,
}

/// The progress of reading one column in parts.
struct Reading {
    column: SQLUSMALLINT,
    c_type: SQLSMALLINT,
    offset: usize,
    finished: bool,
}

/// A record of the application row descriptor.
#[derive(Debug, Clone, Copy, Default)]
struct BoundColumn {
    c_type: Option<SQLSMALLINT>,
    precision: Option<SQLSMALLINT>,
    scale: Option<SQLSMALLINT>,
    target: Option<Target>,
}

#[derive(Debug, Clone, Copy)]
pub struct Target {
    pub pointer: SQLPOINTER,
    pub buffer_length: SQLLEN,
    pub indicator: *mut SQLLEN,
}

#[derive(Debug, Clone, Copy)]
pub struct BoundParameter {
    pub c_type: SQLSMALLINT,
    pub sql_type: SQLSMALLINT,
    pub column_size: SQLULEN,
    pub decimal_digits: SQLSMALLINT,
    pub target: Target,
}

/// Lets `SQLCancel` wake up a sleeping statement from another thread.
#[derive(Default)]
struct Interruption {
    state: Mutex<Execution>,
    changed: Condvar,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Execution {
    #[default]
    Idle,
    Sleeping,
    Cancelled,
}

impl Interruption {
    /// Returns whether the whole time passed.
    fn sleep(&self, duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        let mut state = lock(&self.state);
        *state = Execution::Sleeping;
        while *state == Execution::Sleeping {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            state = self
                .changed
                .wait_timeout(state, remaining)
                .map_or_else(|error| error.into_inner().0, |(state, _)| state);
        }
        std::mem::take(&mut *state) != Execution::Cancelled
    }

    fn cancel(&self) -> bool {
        let mut state = lock(&self.state);
        let sleeping = *state == Execution::Sleeping;
        if sleeping {
            *state = Execution::Cancelled;
            self.changed.notify_all();
        }
        sleeping
    }
}

impl Prepared {
    fn new(connection: &Connection, text: &str) -> Result<Self, Diagnostic> {
        let syntax_error =
            |message: String| Diagnostic::new("42000", format!("[Mock] Syntax error: {message}"));
        let mut parameter_count = count_parameter_markers(text);
        let action = if script::is_command(text) {
            match script::parse(text).map_err(|error| syntax_error(error.to_string()))? {
                Command::Behave(behaviour) => Action::Behave(behaviour),
                command => {
                    parameter_count = 0;
                    Action::Administer(command)
                }
            }
        } else {
            let default_row_count = default_row_count(text);
            let mut behaviour = match (connection.definition(text), default_row_count) {
                (Some(behaviour), _) => behaviour,
                (None, Some(_)) => Behaviour::default(),
                (None, None) => return Err(syntax_error("unknown statement".to_owned())),
            };
            behaviour.row_count = behaviour.row_count.or(default_row_count);
            Action::Behave(behaviour)
        };
        Ok(Self {
            text: text.to_owned(),
            action,
            parameter_count,
        })
    }

    fn rules(&self) -> &[Arc<Rule>] {
        match &self.action {
            Action::Behave(behaviour) => &behaviour.rules,
            Action::Administer(_) => &[],
        }
    }

    const fn is_administrative(&self) -> bool {
        matches!(self.action, Action::Administer(_))
    }

    fn columns(&self) -> Vec<Column> {
        match &self.action {
            Action::Behave(behaviour) if behaviour.returns_bindings => binding_columns(),
            Action::Behave(behaviour) => behaviour.columns.clone(),
            Action::Administer(Command::Journal) => journal_columns(),
            Action::Administer(_) => Vec::new(),
        }
    }
}

/// The row count of the SQL that the driver accepts without a definition.
fn default_row_count(text: &str) -> Option<i64> {
    let word = text
        .trim_start()
        .split(|character: char| !character.is_ascii_alphabetic())
        .next()?;
    match word.to_ascii_uppercase().as_str() {
        "CREATE" | "DROP" => Some(0),
        "INSERT" | "UPDATE" | "DELETE" => Some(1),
        _ => None,
    }
}

fn binding_columns() -> Vec<Column> {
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

fn binding_row(number: SQLUSMALLINT, parameter: &BoundParameter, value: &Value) -> Rows {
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
            indicator.map_or(Value::Null, |indicator| {
                Value::Number(indicator.to_string())
            }),
            value.text().map_or(Value::Null, Value::Text),
        ],
    }
}

fn journal_columns() -> Vec<Column> {
    vec![
        Column::new("seq", DataType::new(SQL_INTEGER, 10, 0)),
        Column::new("call", DataType::new(SQL_VARCHAR, 30, 0)),
        Column::new("detail", DataType::new(SQL_WLONGVARCHAR, 0, 0)),
        Column::new("parameters", DataType::new(SQL_WLONGVARCHAR, 0, 0)),
    ]
}

fn journal_row(entry: Entry) -> Rows {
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

impl Cursor {
    fn row_values(&self) -> Option<&[Value]> {
        let mut index = self.row.checked_sub(1)?;
        for rows in &self.rows {
            if index < rows.count {
                return Some(&rows.values);
            }
            index -= rows.count;
        }
        None
    }

    fn value(&self, column: SQLUSMALLINT) -> Result<Value, Diagnostic> {
        let values = self
            .row_values()
            .ok_or_else(|| Diagnostic::new("24000", "[Mock] Invalid cursor state"))?;
        match usize::from(column)
            .checked_sub(1)
            .and_then(|index| values.get(index))
        {
            Some(Value::RowNumber) => Ok(Value::Number(self.row.to_string())),
            Some(value) => Ok(value.clone()),
            None => Err(invalid_index()),
        }
    }

    fn sql_type(&self, column: SQLUSMALLINT) -> SQLSMALLINT {
        let column = usize::from(column)
            .checked_sub(1)
            .and_then(|index| self.columns.get(index));
        column.map_or(SQL_UNKNOWN_TYPE, |column| column.data_type.code)
    }
}

fn invalid_index() -> Diagnostic {
    Diagnostic::new("07009", "[Mock] Invalid descriptor index")
}

fn truncation() -> Diagnostic {
    Diagnostic::new("01004", "[Mock] String data, right truncated")
}

/// Writes the indicator of a value, which must exist for NULL.
///
/// # Safety
///
/// `target` must be null or valid for writes.
unsafe fn write_indicator(target: *mut SQLLEN, length: Option<SQLLEN>) -> Result<(), Diagnostic> {
    if length.is_none() && target.is_null() {
        return Err(Diagnostic::new(
            "22002",
            "[Mock] Indicator variable required but not supplied",
        ));
    }
    // SAFETY: the caller guarantees the pointer.
    unsafe { write_optional(target, length.unwrap_or(SQL_NULL_DATA)) };
    Ok(())
}

fn byte_length(length: usize) -> SQLLEN {
    SQLLEN::try_from(length).unwrap_or(SQLLEN::MAX)
}

impl BoundColumn {
    /// What to convert a value of this SQL type to.
    fn conversion(&self, c_type: SQLSMALLINT, sql_type: SQLSMALLINT) -> Conversion {
        let c_type = match c_type {
            SQL_ARD_TYPE => self.c_type.unwrap_or(SQL_C_DEFAULT),
            other => other,
        };
        let numeric = self.scale.and_then(|scale| {
            let precision = self.precision.unwrap_or(38);
            Some((u8::try_from(precision).ok()?, i8::try_from(scale).ok()?))
        });
        Conversion {
            c_type: if c_type == SQL_C_DEFAULT {
                default_c_type(sql_type)
            } else {
                c_type
            },
            sql_type,
            numeric,
        }
    }
}

impl BoundParameter {
    /// Reads the bound value.
    ///
    /// # Safety
    ///
    /// The buffer and the indicator must still be valid.
    unsafe fn read(&self) -> Result<Value, Diagnostic> {
        // SAFETY: the caller guarantees the indicator to be valid unless null.
        let indicator = unsafe { self.target.indicator.as_ref() }.copied();
        if indicator == Some(SQL_NULL_DATA) {
            return Ok(Value::Null);
        }
        let c_type = if self.c_type == SQL_C_DEFAULT {
            default_c_type(self.sql_type)
        } else {
            self.c_type
        };
        let null_pointer = self.target.pointer.is_null();
        let length = match (fixed_size(c_type), indicator) {
            (Some(size), _) => size,
            (None, Some(length)) if length >= 0 => length.unsigned_abs(),
            _ if null_pointer => 0,
            (None, None | Some(TERMINATED)) => {
                let unit = if c_type == SQL_C_WCHAR { 2 } else { 1 };
                // SAFETY: the application promises terminated text by `SQL_NTS` or without an indicator.
                unsafe { terminated_length(self.target.pointer, unit) }
            }
            (None, Some(_)) => {
                return Err(Diagnostic::new(
                    "HYC00",
                    "[Mock] Data at execution is not supported",
                ));
            }
        };
        if null_pointer && length > 0 {
            return Err(Diagnostic::new(
                "HY009",
                "[Mock] Invalid use of null pointer",
            ));
        }
        // SAFETY: the application promises this many bytes.
        let bytes = unsafe { read_bytes(self.target.pointer, length) };
        decode(&bytes, c_type, self.sql_type)
            .ok_or_else(|| Diagnostic::new("HY003", "[Mock] Program type out of range"))
    }
}

impl Statement {
    /// Creates a statement at a fixed address, which its descriptors refer to.
    pub fn new(connection: Arc<Connection>) -> Box<Self> {
        let mut statement = Box::new(Self {
            tag: AtomicU32::new(Self::TAG),
            diagnostics: Mutex::default(),
            connection,
            state: Mutex::default(),
            interruption: Interruption::default(),
            descriptors: [Role::AppRow, Role::AppParameter, Role::Row, Role::Parameter]
                .map(Descriptor::new),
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
        if !state
            .prepared
            .as_ref()
            .is_some_and(Prepared::is_administrative)
        {
            self.connection.journal.record(call, detail());
        }
    }

    pub fn prepare(&self, text: &str) -> Outcome {
        let mut state = lock(&self.state);
        if state.cursor.is_some() {
            return Err(Diagnostic::new("24000", "[Mock] Invalid cursor state").into());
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
            return Err(Diagnostic::new("HY010", "[Mock] Function sequence error").into());
        };
        if state.cursor.is_some() {
            return Err(Diagnostic::new("24000", "[Mock] Invalid cursor state").into());
        }
        let mut bindings = Vec::with_capacity(prepared.parameter_count);
        for number in (1..=SQLUSMALLINT::MAX).take(prepared.parameter_count) {
            let Some(parameter) = state.parameters.get(&number) else {
                let message =
                    format!("[Mock] COUNT field incorrect, parameter {number} is not bound");
                return Err(Diagnostic::new("07002", message).into());
            };
            // SAFETY: the application keeps bound buffers valid until execution.
            let value = unsafe { parameter.read() }?;
            bindings.push((number, *parameter, value));
        }
        let behaviour = match &prepared.action {
            Action::Behave(behaviour) => behaviour.clone(),
            Action::Administer(command) => {
                let rows = self.administer(command);
                state.row_count = 0;
                state.executed_columns = Some(prepared.columns());
                state.cursor = rows.map(|rows| Cursor {
                    columns: prepared.columns(),
                    rows,
                    parts: Parts::Known,
                    row: 0,
                    reading: None,
                });
                return Ok(Completion::success());
            }
        };
        let literals: Vec<String> = bindings
            .iter()
            .map(|(_, _, value)| value.literal())
            .collect();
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

        let columns = behaviour
            .executed_columns
            .unwrap_or_else(|| prepared.columns());
        let rows = if behaviour.returns_bindings {
            bindings
                .iter()
                .map(|(number, parameter, value)| binding_row(*number, parameter, value))
                .collect()
        } else {
            behaviour.rows
        };
        state.row_count = if columns.is_empty() {
            SQLLEN::try_from(behaviour.row_count.unwrap_or(0)).unwrap_or(-1)
        } else {
            -1
        };
        state.executed_columns = Some(columns.clone());
        if behaviour.no_data {
            return Ok(Completion::NoData);
        }
        state.cursor = (!columns.is_empty()).then_some(Cursor {
            columns,
            rows,
            parts: behaviour.parts,
            row: 0,
            reading: None,
        });
        Ok(Completion::Success(adjustment.warnings))
    }

    /// Carries out a command for the driver itself, the journal returns rows.
    fn administer(&self, command: &Command) -> Option<Vec<Rows>> {
        match command {
            Command::Journal => {
                return Some(
                    self.connection
                        .journal
                        .entries()
                        .into_iter()
                        .map(journal_row)
                        .collect(),
                );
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
                return Err(
                    Diagnostic::new("HY092", "[Mock] Invalid attribute/option identifier").into(),
                );
            }
        }
        Ok(completion)
    }

    /// The columns after execution, or those that preparing told.
    fn current_columns(state: &State) -> Result<Vec<Column>, Diagnostic> {
        match (&state.executed_columns, &state.prepared) {
            (Some(columns), _) => Ok(columns.clone()),
            (None, Some(prepared)) => Ok(prepared.columns()),
            (None, None) => Err(Diagnostic::new("HY010", "[Mock] Function sequence error")),
        }
    }

    pub fn column_count(&self) -> Result<(SQLSMALLINT, Completion), Failure> {
        let state = lock(&self.state);
        let adjustment = self.check(&state, &Call::new(Function::NumResultCols))?;
        let count = Self::current_columns(&state)?.len();
        let count = SQLSMALLINT::try_from(count).unwrap_or(SQLSMALLINT::MAX);
        Ok((count, Completion::Success(adjustment.warnings)))
    }

    pub fn column_attribute(
        &self,
        number: SQLUSMALLINT,
        field: SQLUSMALLINT,
    ) -> Result<(ColumnAttribute, Completion), Failure> {
        let state = lock(&self.state);
        let call = Call::new(Function::ColAttribute)
            .argument(field)
            .column(number);
        let completion = Completion::Success(self.check(&state, &call)?.warnings);
        let columns = Self::current_columns(&state)?;
        let field = field.cast_signed();
        if field == SQL_DESC_COUNT {
            let count = byte_length(columns.len());
            return Ok((ColumnAttribute::Number(count), completion));
        }
        let column = usize::from(number)
            .checked_sub(1)
            .and_then(|index| columns.get(index));
        let Column {
            name,
            data_type,
            type_name,
            verbose_type,
            unsigned,
        } = column.ok_or_else(invalid_index)?;
        let number = |number: i64| ColumnAttribute::Number(SQLLEN::try_from(number).unwrap_or(0));
        let attribute = match field {
            SQL_DESC_NAME | SQL_DESC_LABEL | SQL_DESC_BASE_COLUMN_NAME => {
                ColumnAttribute::Text(name.clone())
            }
            SQL_DESC_TYPE_NAME | SQL_DESC_LOCAL_TYPE_NAME => {
                ColumnAttribute::Text(type_name.clone())
            }
            SQL_DESC_TYPE => number((*verbose_type).into()),
            SQL_DESC_CONCISE_TYPE => number(data_type.code.into()),
            SQL_DESC_UNSIGNED => number((*unsigned).into()),
            SQL_DESC_PRECISION
            | SQL_DESC_LENGTH
            | SQL_DESC_DISPLAY_SIZE
            | SQL_DESC_OCTET_LENGTH => number(data_type.precision),
            SQL_DESC_SCALE => number(data_type.scale),
            SQL_DESC_NULLABLE => number(SQL_NULLABLE.into()),
            _ => {
                return Err(
                    Diagnostic::new("HY091", "[Mock] Invalid descriptor field identifier").into(),
                );
            }
        };
        Ok((attribute, completion))
    }

    pub fn row_count(&self) -> Result<(SQLLEN, Completion), Failure> {
        let state = lock(&self.state);
        let adjustment = self.check(&state, &Call::new(Function::RowCount))?;
        if state.executed_columns.is_none() {
            return Err(Diagnostic::new("HY010", "[Mock] Function sequence error").into());
        }
        Ok((state.row_count, Completion::Success(adjustment.warnings)))
    }

    pub fn parameter_count(&self) -> Result<(SQLSMALLINT, Completion), Failure> {
        let state = lock(&self.state);
        let adjustment = self.check(&state, &Call::new(Function::NumParams))?;
        let Some(prepared) = &state.prepared else {
            return Err(Diagnostic::new("HY010", "[Mock] Function sequence error").into());
        };
        let count = SQLSMALLINT::try_from(prepared.parameter_count).unwrap_or(SQLSMALLINT::MAX);
        Ok((count, Completion::Success(adjustment.warnings)))
    }

    pub fn describe_parameter(
        &self,
        number: SQLUSMALLINT,
    ) -> Result<(DataType, Completion), Failure> {
        let state = lock(&self.state);
        let adjustment = self.check(&state, &Call::new(Function::DescribeParam).column(number))?;
        let Some(prepared) = &state.prepared else {
            return Err(Diagnostic::new("HY010", "[Mock] Function sequence error").into());
        };
        let index = usize::from(number)
            .checked_sub(1)
            .filter(|index| *index < prepared.parameter_count)
            .ok_or_else(invalid_index)?;
        let described = match &prepared.action {
            Action::Behave(behaviour) if !behaviour.parameters.is_empty() => {
                behaviour.parameters[index % behaviour.parameters.len()].clone()
            }
            _ => None,
        };
        let data_type = described.ok_or_else(|| {
            Diagnostic::new(
                "HYC00",
                "[Mock] The type of the parameter cannot be described",
            )
        })?;
        Ok((data_type, Completion::Success(adjustment.warnings)))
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
        let completion =
            self.complete(&state, &Call::new(Function::BindParameter).column(number))?;
        if number == 0 {
            return Err(invalid_index().into());
        }
        if !is_c_type(parameter.c_type) || parameter.c_type == SQL_ARD_TYPE {
            return Err(Diagnostic::new("HY003", "[Mock] Program type out of range").into());
        }
        if parameter.target.buffer_length < 0 {
            return Err(Diagnostic::new("HY090", "[Mock] Invalid string or buffer length").into());
        }
        state.parameters.insert(number, parameter);
        Ok(completion)
    }

    pub fn bind_column(
        &self,
        number: SQLUSMALLINT,
        c_type: SQLSMALLINT,
        target: Target,
    ) -> Outcome {
        let mut state = lock(&self.state);
        self.record(&state, "SQLBindCol", || {
            format!("{number}: {}", c_type_name(c_type))
        });
        let completion = self.complete(&state, &Call::new(Function::BindCol).column(number))?;
        if number == 0 {
            return Err(invalid_index().into());
        }
        if !is_c_type(c_type) {
            return Err(Diagnostic::new("HY003", "[Mock] Program type out of range").into());
        }
        if target.buffer_length < 0 {
            return Err(Diagnostic::new("HY090", "[Mock] Invalid string or buffer length").into());
        }
        let column = state.columns.entry(number).or_default();
        if c_type != SQL_ARD_TYPE {
            column.c_type = Some(c_type);
        }
        column.target = (!target.pointer.is_null()).then_some(target);
        Ok(completion)
    }

    /// Sets a field of the application row descriptor, which unbinds the column.
    pub fn set_row_descriptor_field(
        &self,
        number: SQLUSMALLINT,
        field: SQLSMALLINT,
        value: SQLSMALLINT,
    ) -> Outcome {
        let mut state = lock(&self.state);
        self.record(&state, "SQLSetDescField", || {
            format!("{number}: {} = {value}", descriptor_field_name(field))
        });
        let call = Call::new(Function::SetDescField)
            .argument(field)
            .column(number);
        let completion = self.complete(&state, &call)?;
        if number == 0 {
            return Err(invalid_index().into());
        }
        let column = state.columns.entry(number).or_default();
        match field {
            SQL_DESC_TYPE | SQL_DESC_CONCISE_TYPE if is_c_type(value) => {
                column.c_type = Some(value)
            }
            SQL_DESC_TYPE | SQL_DESC_CONCISE_TYPE => {
                return Err(
                    Diagnostic::new("HY021", "[Mock] Inconsistent descriptor information").into(),
                );
            }
            SQL_DESC_PRECISION => column.precision = Some(value),
            SQL_DESC_SCALE => column.scale = Some(value),
            _ => {
                return Err(
                    Diagnostic::new("HY091", "[Mock] Invalid descriptor field identifier").into(),
                );
            }
        }
        column.target = None;
        Ok(completion)
    }

    pub fn fetch(&self) -> Outcome {
        let mut state = lock(&self.state);
        let next_row = match &state.cursor {
            Some(cursor) => cursor.row + 1,
            None => return Err(Diagnostic::new("24000", "[Mock] Invalid cursor state").into()),
        };
        let mut warnings = self
            .check(&state, &Call::new(Function::Fetch).row(next_row))?
            .warnings;
        let State {
            cursor, columns, ..
        } = &mut *state;
        let Some(cursor) = cursor else {
            return Ok(Completion::NoData);
        };
        cursor.row = next_row;
        cursor.reading = None;
        if cursor.row_values().is_none() {
            return Ok(Completion::NoData);
        }
        for (number, column) in columns {
            let Some(target) = column
                .target
                .filter(|_| usize::from(*number) <= cursor.columns.len())
            else {
                continue;
            };
            let conversion = column.conversion(SQL_ARD_TYPE, cursor.sql_type(*number));
            let Some(encoded) = cursor.value(*number)?.encode(&conversion)? else {
                // SAFETY: the application keeps bound buffers valid.
                unsafe { write_indicator(target.indicator, None) }?;
                continue;
            };
            // SAFETY: as above, with the length it was bound with.
            let written =
                unsafe { write_value(&encoded, 0, target.pointer, target.buffer_length) }?;
            // SAFETY: as above.
            unsafe { write_indicator(target.indicator, Some(byte_length(encoded.bytes.len()))) }?;
            warnings.extend(written.truncated.then(truncation));
            warnings.extend(encoded.warning);
        }
        Ok(Completion::Success(warnings))
    }

    /// Reads a value of the current row, or its next part.
    ///
    /// # Safety
    ///
    /// The target must be valid for writes, of its buffer length or the size of a fixed C type.
    pub unsafe fn get_data(
        &self,
        number: SQLUSMALLINT,
        c_type: SQLSMALLINT,
        target: Target,
    ) -> Outcome {
        let mut state = lock(&self.state);
        self.record(&state, "SQLGetData", || {
            format!("{number}: {}", c_type_name(c_type))
        });
        let row = state.cursor.as_ref().map_or(0, |cursor| cursor.row);
        let adjustment = self.check(
            &state,
            &Call::new(Function::GetData).column(number).row(row),
        )?;
        if !is_c_type(c_type) {
            return Err(Diagnostic::new("HY003", "[Mock] Program type out of range").into());
        }
        let bound = state.columns.get(&number).copied().unwrap_or_default();
        let Some(cursor) = &mut state.cursor else {
            return Err(Diagnostic::new("24000", "[Mock] Invalid cursor state").into());
        };
        let value = cursor.value(number)?;
        let conversion = bound.conversion(c_type, cursor.sql_type(number));
        let parts = cursor.parts;
        let same = |reading: &Reading| reading.column == number && reading.c_type == c_type;
        if !cursor.reading.as_ref().is_some_and(same) {
            cursor.reading = None;
        }
        let reading = cursor.reading.get_or_insert(Reading {
            column: number,
            c_type,
            offset: 0,
            finished: false,
        });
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
        let written = unsafe {
            write_value(
                &encoded,
                reading.offset,
                target.pointer,
                target.buffer_length,
            )
        }?;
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
        let mut warnings: Vec<Diagnostic> =
            written.truncated.then(truncation).into_iter().collect();
        warnings.extend(encoded.warning);
        warnings.extend(adjustment.warnings);
        Ok(Completion::Success(warnings))
    }

    pub fn attribute(&self, attribute: SQLINTEGER) -> Result<(SQLULEN, Completion), Failure> {
        let state = lock(&self.state);
        let adjustment = self.check(
            &state,
            &Call::new(Function::GetStmtAttr).argument(attribute),
        )?;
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
                let default = SQLULEN::from(matches!(
                    attribute,
                    SQL_ATTR_ROW_ARRAY_SIZE | SQL_ATTR_PARAMSET_SIZE
                ));
                state.attributes.get(&attribute).copied().unwrap_or(default)
            }
        };
        Ok((value, Completion::Success(adjustment.warnings)))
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
