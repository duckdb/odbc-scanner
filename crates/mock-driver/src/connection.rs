//! Environments and connections.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, atomic::AtomicU32},
};

use odbc_defs::*;

use crate::{
    handle::{Completion, Failure, OdbcHandle, Outcome, lock},
    journal::Journal,
    names::{
        SQL_COPT_SS_ACCESS_TOKEN, SQL_COPT_SS_TXN_ISOLATION, completion_name,
        connection_attribute_name, is_connection_attribute,
    },
    script::{Behaviour, Call, Diagnostic, Effect, Function, Rule, Target, parse_behaviour},
};

/// The token that the driver refuses, for tests of that failure.
const REJECTED_TOKEN: &str = "rejected";

#[repr(C)]
pub struct Environment {
    tag: AtomicU32,
    diagnostics: Mutex<Vec<Diagnostic>>,
}

impl Environment {
    pub fn new() -> Self {
        Self {
            tag: AtomicU32::new(Self::TAG),
            diagnostics: Mutex::default(),
        }
    }
}

// SAFETY: the tag is the first field of a `repr(C)` struct.
unsafe impl OdbcHandle for Environment {
    const TAG: u32 = 0x4d4f_4b01;

    fn tag(&self) -> &AtomicU32 {
        &self.tag
    }

    fn diagnostics(&self) -> &Mutex<Vec<Diagnostic>> {
        &self.diagnostics
    }
}

#[repr(C)]
pub struct Connection {
    tag: AtomicU32,
    diagnostics: Mutex<Vec<Diagnostic>>,
    state: Mutex<State>,
    pub journal: Journal,
}

struct State {
    dbms_name: String,
    driver_name: String,
    connected: bool,
    attributes: BTreeMap<SQLINTEGER, SQLULEN>,
    rules: Vec<Arc<Rule>>,
    definitions: Vec<(String, Behaviour)>,
}

// SAFETY: the tag is the first field of a `repr(C)` struct.
unsafe impl OdbcHandle for Connection {
    const TAG: u32 = 0x4d4f_4b02;

    fn tag(&self) -> &AtomicU32 {
        &self.tag
    }

    fn diagnostics(&self) -> &Mutex<Vec<Diagnostic>> {
        &self.diagnostics
    }
}

/// What rules add to a call that they do not fail.
#[derive(Debug, Default)]
pub struct Adjustment {
    pub warnings: Vec<Diagnostic>,
    pub length: Option<SQLLEN>,
}

/// Runs the call past the rules, the first one that fails it wins.
pub fn apply_rules<'a>(
    rules: impl IntoIterator<Item = &'a Arc<Rule>>,
    call: &Call,
) -> Result<Adjustment, Failure> {
    let mut adjustment = Adjustment::default();
    for rule in rules {
        if !rule.applies_to(call) {
            continue;
        }
        match &rule.effect {
            Effect::Fail(diagnostics) => return Err(Failure(diagnostics.clone())),
            Effect::Warn(diagnostics) => adjustment.warnings.extend_from_slice(diagnostics),
            Effect::Length(length) => adjustment.length = Some(*length),
        }
    }
    Ok(adjustment)
}

/// Splits `key=value;…`, a value in braces can contain anything with `}` doubled.
fn parse_connection_string(text: &str) -> Vec<(String, String)> {
    let mut options = Vec::new();
    let mut rest = text;
    while let Some((key, after)) = rest.split_once('=') {
        let mut value = String::new();
        if let Some(braced) = after.strip_prefix('{') {
            let mut characters = braced.char_indices().peekable();
            let mut end = braced.len();
            while let Some((index, character)) = characters.next() {
                if character != '}' {
                    value.push(character);
                } else if characters.next_if(|(_, next)| *next == '}').is_some() {
                    value.push('}');
                } else {
                    end = index + 1;
                    break;
                }
            }
            rest = braced[end..].split_once(';').map_or("", |(_, rest)| rest);
        } else {
            let (plain, remainder) = after.split_once(';').unwrap_or((after, ""));
            plain.clone_into(&mut value);
            rest = remainder;
        }
        options.push((key.trim().to_uppercase(), value));
    }
    options
}

/// The value of a connection attribute as the application passed it.
pub enum AttributeValue {
    Integer(SQLULEN),
    AccessToken(String),
}

impl Connection {
    pub fn new() -> Self {
        Self {
            tag: AtomicU32::new(Self::TAG),
            diagnostics: Mutex::default(),
            state: Mutex::new(State {
                dbms_name: "Mock".to_owned(),
                driver_name: "libodbc_mock_driver.so".to_owned(),
                connected: false,
                attributes: BTreeMap::from([(SQL_ATTR_AUTOCOMMIT, 1)]),
                rules: Vec::new(),
                definitions: Vec::new(),
            }),
            journal: Journal::default(),
        }
    }

    pub fn apply_rules(&self, call: &Call) -> Result<Adjustment, Failure> {
        let rules = lock(&self.state).rules.clone();
        apply_rules(&rules, call)
    }

    fn check(&self, call: &Call) -> Outcome {
        self.apply_rules(call)
            .map(|adjustment| Completion::Success(adjustment.warnings))
    }

    pub fn connect(&self, connection_string: &str) -> Outcome {
        {
            let mut state = lock(&self.state);
            for (key, value) in parse_connection_string(connection_string) {
                match key.as_str() {
                    "DBMS" => state.dbms_name = value,
                    "DRIVER_NAME" => state.driver_name = value,
                    "DEFINE" => {
                        let behaviour = parse_behaviour(&value).map_err(|error| {
                            Diagnostic::new(
                                "HY000",
                                format!("[Mock] Invalid DEFINE option: {error}"),
                            )
                        })?;
                        state.rules.extend(behaviour.rules);
                    }
                    _ => {}
                }
            }
        }
        let completion = self.check(&Call::new(Function::DriverConnect))?;
        lock(&self.state).connected = true;
        Ok(completion)
    }

    pub fn disconnect(&self) -> Outcome {
        let completion = self.check(&Call::new(Function::Disconnect))?;
        lock(&self.state).connected = false;
        Ok(completion)
    }

    pub fn allocate_statement(&self) -> Outcome {
        if !lock(&self.state).connected {
            return Err(Diagnostic::new("08003", "[Mock] Connection not open").into());
        }
        self.check(&Call::new(Function::AllocHandle).argument(SQL_HANDLE_STMT))
    }

    pub fn end_transaction(&self, completion_type: SQLSMALLINT) -> Outcome {
        if !matches!(completion_type, SQL_COMMIT | SQL_ROLLBACK) {
            return Err(
                Diagnostic::new("HY012", "[Mock] Invalid transaction operation code").into(),
            );
        }
        self.journal
            .record("SQLEndTran", completion_name(completion_type));
        self.check(&Call::new(Function::EndTran).argument(completion_type))
    }

    pub fn set_attribute(&self, attribute: SQLINTEGER, value: &AttributeValue) -> Outcome {
        let shown = match value {
            AttributeValue::Integer(number) => number.to_string(),
            AttributeValue::AccessToken(token) => format!("'{token}'"),
        };
        self.journal.record(
            "SQLSetConnectAttr",
            format!("{} = {shown}", connection_attribute_name(attribute)),
        );
        let completion = self.check(&Call::new(Function::SetConnectAttr).argument(attribute))?;
        if !is_connection_attribute(attribute) {
            return Err(
                Diagnostic::new("HY092", "[Mock] Invalid attribute/option identifier").into(),
            );
        }
        match value {
            AttributeValue::AccessToken(token) if token == REJECTED_TOKEN => {
                Err(Diagnostic::new("28000", "[Mock] Access token rejected").into())
            }
            AttributeValue::AccessToken(_) => Ok(completion),
            AttributeValue::Integer(number) => {
                let allowed = match attribute {
                    SQL_ATTR_AUTOCOMMIT => *number <= 1,
                    SQL_ATTR_TXN_ISOLATION => matches!(number, 1 | 2 | 4 | 8),
                    SQL_COPT_SS_TXN_ISOLATION => *number == 32,
                    _ => true,
                };
                if !allowed {
                    return Err(Diagnostic::new("HY024", "[Mock] Invalid attribute value").into());
                }
                lock(&self.state).attributes.insert(attribute, *number);
                Ok(completion)
            }
        }
    }

    pub fn attribute(&self, attribute: SQLINTEGER) -> Result<(SQLULEN, Completion), Failure> {
        let completion = self.check(&Call::new(Function::GetConnectAttr).argument(attribute))?;
        if !is_connection_attribute(attribute) || attribute == SQL_COPT_SS_ACCESS_TOKEN {
            return Err(
                Diagnostic::new("HY092", "[Mock] Invalid attribute/option identifier").into(),
            );
        }
        let value = lock(&self.state)
            .attributes
            .get(&attribute)
            .copied()
            .unwrap_or(0);
        Ok((value, completion))
    }

    pub fn info(&self, info_type: SQLUSMALLINT) -> Result<(Info, Completion), Failure> {
        let completion = self.check(&Call::new(Function::GetInfo).argument(info_type))?;
        let state = lock(&self.state);
        let info = match info_type {
            SQL_DBMS_NAME => Info::Text(state.dbms_name.clone()),
            SQL_DRIVER_NAME => Info::Text(state.driver_name.clone()),
            SQL_DBMS_VER | SQL_DRIVER_VER => Info::Text("01.00.0000".to_owned()),
            SQL_DRIVER_ODBC_VER => Info::Text("03.52".to_owned()),
            SQL_IDENTIFIER_QUOTE_CHAR => Info::Text("\"".to_owned()),
            SQL_CURSOR_COMMIT_BEHAVIOR | SQL_CURSOR_ROLLBACK_BEHAVIOR => {
                Info::Short(SQL_CB_PRESERVE)
            }
            SQL_TXN_CAPABLE => Info::Short(SQL_TC_ALL),
            SQL_MAX_CONCURRENT_ACTIVITIES | SQL_MAX_DRIVER_CONNECTIONS => Info::Short(0),
            SQL_GETDATA_EXTENSIONS => {
                Info::Long(SQL_GD_ANY_COLUMN | SQL_GD_ANY_ORDER | SQL_GD_BOUND)
            }
            _ => {
                return Err(
                    Diagnostic::new("HY096", "[Mock] Information type out of range").into(),
                );
            }
        };
        Ok((info, completion))
    }

    pub fn define(&self, target: &Target, behaviour: &Behaviour) {
        let mut state = lock(&self.state);
        match target {
            Target::Connection => state.rules.extend_from_slice(&behaviour.rules),
            Target::StatementsStartingWith(prefix) => {
                state.definitions.push((prefix.clone(), behaviour.clone()));
            }
        }
    }

    pub fn undefine(&self) {
        let mut state = lock(&self.state);
        state.rules.clear();
        state.definitions.clear();
    }

    /// The latest definition for statements that start like this one.
    pub fn definition(&self, sql: &str) -> Option<Behaviour> {
        let state = lock(&self.state);
        let definition = state
            .definitions
            .iter()
            .rev()
            .find(|(prefix, _)| sql.starts_with(prefix));
        definition.map(|(_, behaviour)| behaviour.clone())
    }
}

/// A result of `SQLGetInfo`.
pub enum Info {
    Text(String),
    Short(u16),
    Long(u32),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(text: &str) -> Vec<(String, String)> {
        parse_connection_string(text)
    }

    #[test]
    fn connection_strings_are_split() {
        let expected = [("DRIVER", "x"), ("DBMS", "Spark SQL"), ("PWD", "a}b;c")];
        let expected = expected.map(|(key, value)| (key.to_owned(), value.to_owned()));
        assert_eq!(options("Driver={x};DBMS=Spark SQL;pwd={a}}b;c};"), expected);
        assert_eq!(options(""), []);
        assert_eq!(
            options("key={open"),
            [("KEY".to_owned(), "open".to_owned())]
        );
    }

    #[test]
    fn attributes_are_validated() {
        let connection = Connection::new();
        let set =
            |attribute, value| connection.set_attribute(attribute, &AttributeValue::Integer(value));
        assert!(set(SQL_ATTR_AUTOCOMMIT, 0).is_ok());
        assert_eq!(connection.attribute(SQL_ATTR_AUTOCOMMIT).unwrap().0, 0);
        assert_eq!(set(SQL_ATTR_AUTOCOMMIT, 2).unwrap_err().0[0].state, "HY024");
        assert_eq!(set(31_000, 2).unwrap_err().0[0].state, "HY092");
    }

    #[test]
    fn the_latest_matching_definition_wins() {
        let connection = Connection::new();
        for count in [1, 2] {
            let behaviour = parse_behaviour(&format!("COUNT {count}")).unwrap();
            connection.define(
                &Target::StatementsStartingWith("INSERT".to_owned()),
                &behaviour,
            );
        }
        assert_eq!(
            connection.definition("INSERT INTO t").unwrap().row_count,
            Some(2)
        );
        assert!(connection.definition("DELETE").is_none());
        connection.undefine();
        assert!(connection.definition("INSERT INTO t").is_none());
    }
}
