use std::sync::Arc;

use super::rows::{binding_columns, journal_columns};
use crate::{
    connection::Connection,
    lexer::count_parameter_markers,
    script::{self, Behaviour, Column, Command, Diagnostic, Rule, SyntaxError},
};

pub struct Prepared {
    pub text: String,
    pub action: Action,
    pub parameter_count: usize,
}

pub enum Action {
    Behave(Behaviour),
    /// Commands for the driver itself, which neither the journal nor rules see.
    Administer(Command),
}

impl Prepared {
    pub fn new(connection: &Connection, text: &str) -> Result<Self, Diagnostic> {
        let syntax_error = |message: String| Diagnostic::new("42000", format!("[Mock] Syntax error: {message}"));
        let mut parameter_count = count_parameter_markers(text);
        let action = if script::is_command(text) {
            match text.parse().map_err(|SyntaxError(message)| syntax_error(message))? {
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

    pub fn rules(&self) -> &[Arc<Rule>] {
        match &self.action {
            Action::Behave(behaviour) => &behaviour.rules,
            Action::Administer(_) => &[],
        }
    }

    pub const fn is_administrative(&self) -> bool {
        matches!(self.action, Action::Administer(_))
    }

    pub fn columns(&self) -> Vec<Column> {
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
