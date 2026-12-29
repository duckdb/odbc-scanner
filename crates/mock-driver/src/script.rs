//! Parser of the command language that the crate documentation describes.

use std::{
    fmt,
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use odbc_defs::*;

use crate::{
    lexer::{Lexer, Token},
    names,
    value::{Value, parse_hex, parse_timestamp, parse_wide},
};

/// Upper bound for `repeat` and `ROWS`, so that a typing error does not exhaust the memory.
const MAX_REPEAT: u64 = 100_000_000;

#[derive(Debug, PartialEq, Eq)]
pub struct SyntaxError(pub String);

impl fmt::Display for SyntaxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

pub type ParseResult<T> = Result<T, SyntaxError>;

/// A statement text in the command language.
#[derive(Debug)]
pub enum Command {
    /// Clauses that say how the statement behaves.
    Behave(Behaviour),
    /// `JOURNAL`: a result set with the recorded calls.
    Journal,
    /// `CLEAR JOURNAL`
    ClearJournal,
    /// `DEFINE … AS …`
    Define(Target, Behaviour),
    /// `UNDEFINE`
    Undefine,
}

/// What a `DEFINE` applies to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Connection,
    StatementsStartingWith(String),
}

#[derive(Debug, Clone, Default)]
pub struct Behaviour {
    pub columns: Vec<Column>,
    /// The columns after execution, when they differ from those after preparation.
    pub executed_columns: Option<Vec<Column>>,
    pub rows: Vec<Rows>,
    pub row_count: Option<i64>,
    pub no_data: bool,
    pub parts: Parts,
    /// Types of the parameters, repeated when the text has more markers; `None` for a marker that cannot be described.
    pub parameters: Vec<Option<DataType>>,
    pub returns_bindings: bool,
    pub sleep: Option<Duration>,
    pub rules: Vec<Arc<Rule>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rows {
    pub count: u64,
    pub values: Vec<Value>,
}

/// How `SQLGetData` hands out a value that does not fit into the buffer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Parts {
    /// In parts, reporting the remaining length.
    #[default]
    Known,
    /// In parts, reporting `SQL_NO_TOTAL`.
    Unknown,
    /// Every call starts at the beginning of the value.
    Single,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataType {
    pub code: SQLSMALLINT,
    pub precision: i64,
    pub scale: i64,
}

impl DataType {
    pub const fn new(code: SQLSMALLINT, precision: i64, scale: i64) -> Self {
        Self { code, precision, scale }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub data_type: DataType,
    pub type_name: String,
    /// `SQL_DESC_TYPE`, which differs from the concise type for dates and times.
    pub verbose_type: SQLSMALLINT,
    pub unsigned: bool,
}

impl Column {
    pub fn new(name: impl Into<String>, data_type: DataType) -> Self {
        let code = data_type.code;
        let full_name = names::sql_type_name(code);
        let short_name = full_name.strip_prefix("SQL_").unwrap_or(&full_name);
        Self {
            name: name.into(),
            type_name: short_name.strip_prefix("TYPE_").unwrap_or(short_name).to_owned(),
            verbose_type: match code {
                SQL_TYPE_DATE | SQL_TYPE_TIME | SQL_TYPE_TIMESTAMP => SQL_DATETIME,
                SQL_INTERVAL_YEAR..=SQL_INTERVAL_MINUTE_TO_SECOND => SQL_INTERVAL,
                _ => code,
            },
            unsigned: false,
            data_type,
        }
    }
}

/// The ODBC functions that a rule can apply to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Function {
    AllocHandle,
    BindCol,
    BindParameter,
    Cancel,
    ColAttribute,
    DescribeParam,
    Disconnect,
    DriverConnect,
    EndTran,
    ExecDirect,
    Execute,
    Fetch,
    FreeStmt,
    GetConnectAttr,
    GetData,
    GetInfo,
    GetStmtAttr,
    NumParams,
    NumResultCols,
    Prepare,
    RowCount,
    SetConnectAttr,
    SetDescField,
}

const FUNCTIONS: &[(&str, Function)] = &[
    ("SQLAllocHandle", Function::AllocHandle),
    ("SQLBindCol", Function::BindCol),
    ("SQLBindParameter", Function::BindParameter),
    ("SQLCancel", Function::Cancel),
    ("SQLColAttribute", Function::ColAttribute),
    ("SQLDescribeParam", Function::DescribeParam),
    ("SQLDisconnect", Function::Disconnect),
    ("SQLDriverConnect", Function::DriverConnect),
    ("SQLEndTran", Function::EndTran),
    ("SQLExecDirect", Function::ExecDirect),
    ("SQLExecute", Function::Execute),
    ("SQLFetch", Function::Fetch),
    ("SQLFreeStmt", Function::FreeStmt),
    ("SQLGetConnectAttr", Function::GetConnectAttr),
    ("SQLGetData", Function::GetData),
    ("SQLGetInfo", Function::GetInfo),
    ("SQLGetStmtAttr", Function::GetStmtAttr),
    ("SQLNumParams", Function::NumParams),
    ("SQLNumResultCols", Function::NumResultCols),
    ("SQLPrepare", Function::Prepare),
    ("SQLRowCount", Function::RowCount),
    ("SQLSetConnectAttr", Function::SetConnectAttr),
    ("SQLSetDescField", Function::SetDescField),
];

impl Function {
    pub fn name(self) -> &'static str {
        FUNCTIONS
            .iter()
            .find(|(_, function)| *function == self)
            .map_or("", |(name, _)| *name)
    }
}

impl FromStr for Function {
    type Err = SyntaxError;

    fn from_str(name: &str) -> ParseResult<Self> {
        FUNCTIONS
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
            .map(|(_, function)| *function)
            .ok_or_else(|| SyntaxError(format!("unknown function {name}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub state: String,
    pub native_error: i32,
    pub message: String,
}

impl Diagnostic {
    pub fn new(state: &str, message: impl Into<String>) -> Self {
        Self {
            state: state.to_owned(),
            native_error: 0,
            message: message.into(),
        }
    }
}

macro_rules! diagnostics {
    ($($name:ident: $state:literal $message:literal,)+) => {
        /// What more than one function reports.
        impl Diagnostic {
            $(pub fn $name() -> Self {
                Self::new($state, concat!("[Mock] ", $message))
            })+
        }
    };
}

diagnostics! {
    function_sequence: "HY010" "Function sequence error",
    invalid_cursor: "24000" "Invalid cursor state",
    invalid_index: "07009" "Invalid descriptor index",
    invalid_length: "HY090" "Invalid string or buffer length",
    invalid_c_type: "HY003" "Program type out of range",
    null_pointer: "HY009" "Invalid use of null pointer",
    unknown_field: "HY091" "Invalid descriptor field identifier",
    unknown_attribute: "HY092" "Invalid attribute/option identifier",
    invalid_attribute_value: "HY024" "Invalid attribute value",
    truncated_text: "01004" "String data, right truncated",
    truncated_fraction: "01S07" "Fractional truncation",
    out_of_range: "22003" "Numeric value out of range",
    invalid_text: "22018" "Invalid character value for cast specification",
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    Fail(Vec<Diagnostic>),
    Warn(Vec<Diagnostic>),
    /// `SQLGetData` reports this length instead of the right one.
    Length(SQLLEN),
}

/// Changes the outcome of the calls that match all given conditions.
#[derive(Debug)]
pub struct Rule {
    pub function: Function,
    pub argument: Option<i64>,
    pub column: Option<u64>,
    pub row: Option<u64>,
    /// Only the n-th call that matches the other conditions.
    pub call: Option<u64>,
    pub effect: Effect,
    matched_calls: AtomicU64,
}

/// One call of an ODBC function, as rules see it.
#[derive(Debug, Clone, Copy)]
pub struct Call {
    pub function: Function,
    pub argument: Option<i64>,
    /// The number of a column or parameter.
    pub column: Option<u64>,
    pub row: Option<u64>,
}

impl Call {
    pub const fn new(function: Function) -> Self {
        Self {
            function,
            argument: None,
            column: None,
            row: None,
        }
    }

    pub fn argument(self, argument: impl Into<i64>) -> Self {
        Self {
            argument: Some(argument.into()),
            ..self
        }
    }

    pub fn column(self, column: u16) -> Self {
        Self {
            column: Some(column.into()),
            ..self
        }
    }

    pub const fn row(self, row: u64) -> Self {
        Self { row: Some(row), ..self }
    }
}

impl Rule {
    /// Whether the rule applies to the call, which it counts.
    pub fn applies_to(&self, call: &Call) -> bool {
        let matches = self.function == call.function
            && (self.argument.is_none() || self.argument == call.argument)
            && (self.column.is_none() || self.column == call.column)
            && (self.row.is_none() || self.row == call.row);
        if !matches {
            return false;
        }

        let number = self.matched_calls.fetch_add(1, Ordering::Relaxed) + 1;
        self.call.is_none_or(|wanted| wanted == number)
    }
}

const FIRST_WORDS: &[&str] = &[
    "BINDINGS", "CLEAR", "COLUMNS", "COUNT", "DEFINE", "EXECUTED", "FAIL", "JOURNAL", "LENGTH", "NO", "PARAMS",
    "PARTS", "ROW", "ROWS", "SLEEP", "UNDEFINE", "WARN",
];

/// Whether the text is meant to be in the command language.
pub fn is_command(text: &str) -> bool {
    let first = text.split(|character: char| !character.is_ascii_alphabetic()).next();
    first.is_some_and(|word| FIRST_WORDS.contains(&word))
}

impl FromStr for Command {
    type Err = SyntaxError;

    fn from_str(text: &str) -> ParseResult<Self> {
        Parser::parse_all(text, Parser::command)
    }
}

/// Clauses without a leading `DEFINE … AS`.
impl FromStr for Behaviour {
    type Err = SyntaxError;

    fn from_str(text: &str) -> ParseResult<Self> {
        Parser::parse_all(text, Parser::behaviour)
    }
}

struct Parser {
    tokens: Vec<Token>,
    position: usize,
}

impl Parser {
    /// Parses a text that has nothing behind the `item`.
    fn parse_all<T>(text: &str, item: impl FnOnce(&mut Self) -> ParseResult<T>) -> ParseResult<T> {
        let mut parser = Self {
            tokens: Lexer::new(text).tokens()?,
            position: 0,
        };
        let parsed = item(&mut parser)?;
        parser.expect_end()?;
        Ok(parsed)
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.position)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.position).cloned();
        self.position += 1;
        token
    }

    fn accept_symbol(&mut self, symbol: char) -> bool {
        let found = self.peek() == Some(&Token::Symbol(symbol));
        if found {
            self.position += 1;
        }
        found
    }

    fn accept_word(&mut self, word: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Word(candidate)) if candidate == word);
        if found {
            self.position += 1;
        }
        found
    }

    fn unexpected<T>(token: Option<Token>, expected: &str) -> ParseResult<T> {
        let found = token.map_or_else(|| "the end".to_owned(), |token| token.to_string());
        Err(SyntaxError(format!("expected {expected}, found {found}")))
    }

    fn expect_symbol(&mut self, symbol: char) -> ParseResult<()> {
        if self.accept_symbol(symbol) {
            return Ok(());
        }
        Self::unexpected(self.next(), &format!("'{symbol}'"))
    }

    fn expect_word(&mut self, word: &str) -> ParseResult<()> {
        if self.accept_word(word) {
            return Ok(());
        }
        Self::unexpected(self.next(), word)
    }

    fn expect_end(&mut self) -> ParseResult<()> {
        self.next()
            .map_or(Ok(()), |token| Self::unexpected(Some(token), "the end"))
    }

    fn string(&mut self) -> ParseResult<String> {
        match self.next() {
            Some(Token::Text(text)) => Ok(text),
            other => Self::unexpected(other, "a string"),
        }
    }

    fn integer<T: TryFrom<i64>>(&mut self) -> ParseResult<T> {
        match self.next() {
            Some(Token::Number(text)) => text
                .parse::<i64>()
                .ok()
                .and_then(|number| T::try_from(number).ok())
                .ok_or_else(|| SyntaxError(format!("number {text} is not allowed here"))),
            other => Self::unexpected(other, "a number"),
        }
    }

    fn separated<T>(&mut self, mut item: impl FnMut(&mut Self) -> ParseResult<T>) -> ParseResult<Vec<T>> {
        let mut items = vec![item(self)?];
        while self.accept_symbol(',') {
            items.push(item(self)?);
        }
        Ok(items)
    }

    fn command(&mut self) -> ParseResult<Command> {
        if self.accept_word("JOURNAL") {
            return Ok(Command::Journal);
        }
        if self.accept_word("CLEAR") {
            self.expect_word("JOURNAL")?;
            return Ok(Command::ClearJournal);
        }
        if self.accept_word("UNDEFINE") {
            return Ok(Command::Undefine);
        }
        if self.accept_word("DEFINE") {
            let target = if self.accept_word("CONNECTION") {
                Target::Connection
            } else {
                Target::StatementsStartingWith(self.string()?)
            };
            self.expect_word("AS")?;
            return Ok(Command::Define(target, self.behaviour()?));
        }
        self.behaviour().map(Command::Behave)
    }

    fn behaviour(&mut self) -> ParseResult<Behaviour> {
        let mut behaviour = Behaviour::default();
        loop {
            self.clause(&mut behaviour)?;
            if !self.accept_symbol(';') || self.peek().is_none() {
                break;
            }
        }

        let widths = [Some(&behaviour.columns), behaviour.executed_columns.as_ref()];
        for rows in &behaviour.rows {
            if !widths
                .iter()
                .flatten()
                .any(|columns| columns.len() == rows.values.len())
            {
                return Err(SyntaxError(format!(
                    "a row has {} values for {} columns",
                    rows.values.len(),
                    behaviour.columns.len()
                )));
            }
        }
        Ok(behaviour)
    }

    fn clause(&mut self, behaviour: &mut Behaviour) -> ParseResult<()> {
        let word = match self.next() {
            Some(Token::Word(word)) => word,
            other => return Self::unexpected(other, "a clause"),
        };
        match word.as_str() {
            "COLUMNS" => behaviour.columns = self.separated(Self::column)?,
            "EXECUTED" if self.accept_word("NONE") => behaviour.executed_columns = Some(Vec::new()),
            "EXECUTED" => behaviour.executed_columns = Some(self.separated(Self::column)?),
            "ROW" => {
                let values = self.separated(Self::value)?;
                behaviour.rows.push(Rows { count: 1, values });
            }
            "ROWS" => {
                let count = self.repetitions()?;
                let values = self.separated(Self::value)?;
                behaviour.rows.push(Rows { count, values });
            }
            "COUNT" => behaviour.row_count = Some(self.integer()?),
            "NO" => {
                self.expect_word("DATA")?;
                behaviour.no_data = true;
            }
            "PARTS" => {
                behaviour.parts = match self.next() {
                    Some(Token::Word(word)) if word == "KNOWN" => Parts::Known,
                    Some(Token::Word(word)) if word == "UNKNOWN" => Parts::Unknown,
                    Some(Token::Word(word)) if word == "SINGLE" => Parts::Single,
                    other => return Self::unexpected(other, "KNOWN, UNKNOWN or SINGLE"),
                }
            }
            "PARAMS" => behaviour.parameters = self.separated(Self::parameter)?,
            "BINDINGS" => {
                behaviour.parameters = self.separated(Self::parameter)?;
                behaviour.returns_bindings = true;
            }
            "SLEEP" => behaviour.sleep = Some(Duration::from_millis(self.integer()?)),
            "FAIL" => {
                let rule = self.rule(|parser| parser.separated(Self::diagnostic).map(Effect::Fail))?;
                behaviour.rules.push(rule);
            }
            "WARN" => {
                let rule = self.rule(|parser| parser.separated(Self::diagnostic).map(Effect::Warn))?;
                behaviour.rules.push(rule);
            }
            "LENGTH" => {
                let length = if self.accept_word("NO_TOTAL") {
                    SQL_NO_TOTAL
                } else {
                    self.integer()?
                };
                behaviour
                    .rules
                    .push(self.conditions(Function::GetData, None, |_| Ok(Effect::Length(length)))?);
            }
            _ => return Self::unexpected(Some(Token::Word(word)), "a clause"),
        }
        Ok(())
    }

    fn repetitions(&mut self) -> ParseResult<u64> {
        let count = self.integer()?;
        if count > MAX_REPEAT {
            return Err(SyntaxError(format!("more than {MAX_REPEAT} repetitions")));
        }
        Ok(count)
    }

    fn data_type(&mut self) -> ParseResult<DataType> {
        let code = match self.next() {
            Some(Token::Word(name)) => {
                names::sql_type(&name).ok_or_else(|| SyntaxError(format!("unknown type {name}")))?
            }
            Some(Token::Number(text)) => text
                .parse()
                .map_err(|_| SyntaxError(format!("invalid type code {text}")))?,
            other => return Self::unexpected(other, "a type"),
        };
        let mut data_type = DataType::new(code, 0, 0);
        if self.accept_symbol('(') {
            data_type.precision = self.integer()?;
            if self.accept_symbol(',') {
                data_type.scale = self.integer()?;
            }
            self.expect_symbol(')')?;
        }
        Ok(data_type)
    }

    fn column(&mut self) -> ParseResult<Column> {
        let name = match self.next() {
            Some(Token::Word(name) | Token::QuotedName(name)) => name,
            other => return Self::unexpected(other, "a column name"),
        };
        let mut column = Column::new(name, self.data_type()?);

        loop {
            if self.accept_word("UNSIGNED") {
                column.unsigned = true;
            } else if self.accept_word("NAMED") {
                column.type_name = self.string()?;
            } else if self.accept_word("VERBOSE") {
                column.verbose_type = self.integer()?;
            } else {
                return Ok(column);
            }
        }
    }

    fn parameter(&mut self) -> ParseResult<Option<DataType>> {
        self.expect_symbol('?')?;
        match self.peek() {
            Some(Token::Word(_) | Token::Number(_)) => self.data_type().map(Some),
            _ => Ok(None),
        }
    }

    fn rule(&mut self, effect: impl FnOnce(&mut Self) -> ParseResult<Effect>) -> ParseResult<Arc<Rule>> {
        let function = match self.next() {
            Some(Token::Word(name)) => name.parse()?,
            other => return Self::unexpected(other, "a function name"),
        };
        let mut argument = None;
        if self.accept_symbol('(') {
            argument = Some(match self.next() {
                Some(Token::Word(name)) => {
                    names::argument_value(&name).ok_or_else(|| SyntaxError(format!("unknown constant {name}")))?
                }
                Some(Token::Number(text)) => text
                    .parse()
                    .map_err(|_| SyntaxError(format!("invalid argument {text}")))?,
                other => return Self::unexpected(other, "a constant"),
            });
            self.expect_symbol(')')?;
        }
        self.conditions(function, argument, effect)
    }

    fn conditions(
        &mut self,
        function: Function,
        argument: Option<i64>,
        effect: impl FnOnce(&mut Self) -> ParseResult<Effect>,
    ) -> ParseResult<Arc<Rule>> {
        let (mut column, mut row, mut call) = (None, None, None);

        loop {
            if self.accept_word("COLUMN") {
                column = Some(self.integer()?);
            } else if self.accept_word("ROW") {
                row = Some(self.integer()?);
            } else if self.accept_word("CALL") {
                call = Some(self.integer()?);
            } else {
                break;
            }
        }
        Ok(Arc::new(Rule {
            function,
            argument,
            column,
            row,
            call,
            effect: effect(self)?,
            matched_calls: AtomicU64::new(0),
        }))
    }

    fn diagnostic(&mut self) -> ParseResult<Diagnostic> {
        let state = self.string()?;
        if state.len() != SQL_SQLSTATE_SIZE || !state.is_ascii() {
            return Err(SyntaxError(format!("'{state}' is not an SQLSTATE")));
        }
        Ok(Diagnostic {
            state,
            native_error: self.integer()?,
            message: self.string()?,
        })
    }

    fn value(&mut self) -> ParseResult<Value> {
        match self.next() {
            Some(Token::Text(text)) => Ok(Value::Text(text)),
            Some(Token::Number(text)) => Ok(Value::Number(text)),
            Some(Token::Prefixed(prefix, text)) => {
                let parsed = match prefix.as_str() {
                    "x" => parse_hex(&text).map(Value::Binary),
                    "w" => parse_wide(&text).map(Value::Wide),
                    "d" => text.parse().ok().map(Value::Date),
                    "t" => text.parse().ok().map(Value::Time),
                    "ts" => parse_timestamp(&text),
                    "g" => text.parse().ok().map(Value::Guid),
                    _ => return Err(SyntaxError(format!("unknown literal prefix {prefix}"))),
                };
                parsed.ok_or_else(|| SyntaxError(format!("invalid literal {prefix}'{text}'")))
            }
            Some(Token::Word(word)) => match word.as_str() {
                "NULL" => Ok(Value::Null),
                "rownum" => Ok(Value::RowNumber),
                "num" => self.numeric(),
                "repeat" => {
                    self.expect_symbol('(')?;
                    let value = self.value()?;
                    self.expect_symbol(',')?;
                    let count = self.repetitions()?;
                    self.expect_symbol(')')?;
                    let count = usize::try_from(count).unwrap_or(usize::MAX);
                    match value {
                        Value::Text(text) => Ok(Value::Text(text.repeat(count))),
                        Value::Binary(bytes) => Ok(Value::Binary(bytes.repeat(count))),
                        _ => Err(SyntaxError("only text and binary can be repeated".to_owned())),
                    }
                }
                _ => Self::unexpected(Some(Token::Word(word)), "a value"),
            },
            other => Self::unexpected(other, "a value"),
        }
    }

    /// `num(unscaled, scale[, precision])`
    fn numeric(&mut self) -> ParseResult<Value> {
        self.expect_symbol('(')?;
        let text = match self.next() {
            Some(Token::Number(text)) => text,
            other => return Self::unexpected(other, "a number"),
        };
        let digits = text.strip_prefix('-');
        let magnitude: u128 = digits
            .unwrap_or(&text)
            .parse()
            .map_err(|_| SyntaxError(format!("{text} is not a 128 bit integer")))?;
        self.expect_symbol(',')?;
        let scale = self.integer()?;
        let precision = if self.accept_symbol(',') { self.integer()? } else { 38 };
        self.expect_symbol(')')?;
        Ok(Value::Numeric(SQL_NUMERIC_STRUCT {
            precision,
            scale,
            sign: u8::from(digits.is_none()),
            val: magnitude.to_le_bytes(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn behaviour(text: &str) -> Behaviour {
        text.parse().unwrap()
    }

    fn error(text: &str) -> String {
        text.parse::<Command>().unwrap_err().0
    }

    #[test]
    fn columns_have_types_and_modifiers() {
        let parsed = behaviour("COLUMNS a INTEGER UNSIGNED, \"b c\" DECIMAL(10,-2) NAMED 'NUMBER', c -154 VERBOSE 9");
        let [first, second, third] = parsed.columns.try_into().unwrap();
        assert!(first.unsigned);
        assert_eq!(first.data_type, DataType::new(SQL_INTEGER, 0, 0));
        assert_eq!(second.name, "b c");
        assert_eq!(second.data_type, DataType::new(SQL_DECIMAL, 10, -2));
        assert_eq!(second.type_name, "NUMBER");
        assert_eq!((third.data_type.code, third.verbose_type), (-154, 9));
        assert_eq!(third.type_name, "SS_TIME2");
    }

    #[test]
    fn dates_have_another_verbose_type() {
        let column = Column::new("a", DataType::new(SQL_TYPE_TIMESTAMP, 0, 0));
        assert_eq!(
            (column.verbose_type, column.type_name.as_str()),
            (SQL_DATETIME, "TIMESTAMP")
        );
    }

    #[test]
    fn rows_have_literals_of_every_kind() {
        let parsed = behaviour(
            "COLUMNS a INTEGER, b INTEGER, c INTEGER, d INTEGER, e INTEGER; \
             ROW NULL, -1.5e3, 'it''s', x'00ff', repeat('ab', 2); ROWS 3 rownum, w'D800', d'2020-01-02', t'1:2:3.5', num(-12, -3, 9);",
        );
        let expected = [
            Value::Null,
            Value::Number("-1.5e3".to_owned()),
            Value::Text("it's".to_owned()),
            Value::Binary(vec![0, 255]),
            Value::Text("abab".to_owned()),
        ];
        assert_eq!(parsed.rows[0].values, expected);
        assert_eq!(parsed.rows[1].count, 3);
        assert_eq!(parsed.rows[1].values[1], Value::Wide(vec![0xD800]));
        let mut val = [0; 16];
        val[0] = 12;
        let numeric = SQL_NUMERIC_STRUCT {
            precision: 9,
            scale: -3,
            sign: 0,
            val,
        };
        assert_eq!(parsed.rows[1].values[4], Value::Numeric(numeric));
    }

    #[test]
    fn rules_match_all_their_conditions() {
        let parsed = behaviour("FAIL SQLGetData COLUMN 2 ROW 3 CALL 2 'HY000' -7 'Failed', '01000' 1 'More'");
        let rule = &parsed.rules[0];
        let call = Call::new(Function::GetData).column(2).row(3);
        assert!(!rule.applies_to(&Call::new(Function::GetData).column(1).row(3)));
        assert!(!rule.applies_to(&Call::new(Function::Fetch).row(3)));
        assert!(!rule.applies_to(&call));
        assert!(rule.applies_to(&call));
        assert!(!rule.applies_to(&call));
        let Effect::Fail(diagnostics) = &rule.effect else {
            panic!("not a failure");
        };
        assert_eq!(diagnostics[0].native_error, -7);
        assert_eq!(diagnostics[1].state, "01000");
    }

    #[test]
    fn arguments_are_constants_or_numbers() {
        let parsed = behaviour(
            "WARN SQLEndTran(SQL_ROLLBACK) '01000' 1 'w'; FAIL SQLSetConnectAttr(102) 'HY000' 1 'f'; LENGTH NO_TOTAL CALL 1",
        );
        assert_eq!(parsed.rules[0].argument, Some(1));
        assert_eq!(parsed.rules[1].argument, Some(102));
        assert_eq!(parsed.rules[2].effect, Effect::Length(SQL_NO_TOTAL));
        assert_eq!(parsed.rules[2].function, Function::GetData);
    }

    #[test]
    fn parameters_can_lack_a_type() {
        let parsed = behaviour("BINDINGS ?, ? VARCHAR(10), ? 4711");
        assert!(parsed.returns_bindings);
        let expected = [
            None,
            Some(DataType::new(SQL_VARCHAR, 10, 0)),
            Some(DataType::new(4711, 0, 0)),
        ];
        assert_eq!(parsed.parameters, expected);
    }

    #[test]
    fn other_clauses() {
        let parsed = behaviour("COUNT -1; NO DATA; PARTS UNKNOWN; SLEEP 5; EXECUTED NONE");
        assert_eq!(parsed.row_count, Some(-1));
        assert!(parsed.no_data);
        assert_eq!(parsed.parts, Parts::Unknown);
        assert_eq!(parsed.sleep, Some(Duration::from_millis(5)));
        assert_eq!(parsed.executed_columns, Some(Vec::new()));
    }

    #[test]
    fn commands_for_the_driver() {
        assert!(matches!("JOURNAL".parse(), Ok(Command::Journal)));
        assert!(matches!("CLEAR JOURNAL".parse(), Ok(Command::ClearJournal)));
        assert!(matches!("UNDEFINE".parse(), Ok(Command::Undefine)));
        assert!(matches!(
            "DEFINE CONNECTION AS COUNT 1".parse(),
            Ok(Command::Define(Target::Connection, _))
        ));
        let Ok(Command::Define(Target::StatementsStartingWith(prefix), _)) = "DEFINE 'INSERT' AS COUNT 1".parse()
        else {
            panic!("not a definition");
        };
        assert_eq!(prefix, "INSERT");
    }

    #[test]
    fn only_command_words_start_a_command() {
        assert!(is_command("COLUMNS a INTEGER"));
        assert!(is_command("ROW"));
        assert!(!is_command("INSERT INTO t"));
        assert!(!is_command("columns"));
        assert!(!is_command(""));
    }

    #[test]
    fn errors_tell_what_was_expected() {
        assert_eq!(error("COLUMNS a NOTHING"), "unknown type NOTHING");
        assert_eq!(error("COLUMNS a INTEGER ROW 1"), "expected the end, found ROW");
        assert_eq!(error("COLUMNS a INTEGER; ROW 1, 2"), "a row has 2 values for 1 columns");
        assert_eq!(error("ROW d'2020'"), "invalid literal d'2020'");
        assert_eq!(error("ROW num(1)"), "expected ',', found ')'");
        assert_eq!(error("FAIL SQLNothing 'HY000' 1 'x'"), "unknown function SQLNothing");
        assert_eq!(error("FAIL SQLFetch 'HY0' 1 'x'"), "'HY0' is not an SQLSTATE");
        assert_eq!(
            error("FAIL SQLEndTran(NOTHING) 'HY000' 1 'x'"),
            "unknown constant NOTHING"
        );
        assert_eq!(error("SLEEP -1"), "number -1 is not allowed here");
        assert_eq!(error("PARTS"), "expected KNOWN, UNKNOWN or SINGLE, found the end");
        assert_eq!(error("ROW repeat('x', 100000001)"), "more than 100000000 repetitions");
    }
}
