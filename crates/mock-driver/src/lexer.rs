//! Tokens of the command language, and parameter markers of any SQL text.

use std::fmt;

use crate::script::{ParseResult, SyntaxError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Word(String),
    /// `"name"`
    QuotedName(String),
    /// Digits with an optional sign, fraction and exponent.
    Number(String),
    /// `'text'`
    Text(String),
    /// `prefix'text'`
    Prefixed(String, String),
    Symbol(char),
}

impl fmt::Display for Token {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Word(text) | Self::Number(text) => formatter.write_str(text),
            Self::QuotedName(text) => write!(formatter, "\"{text}\""),
            Self::Text(text) => write!(formatter, "'{text}'"),
            Self::Prefixed(prefix, text) => write!(formatter, "{prefix}'{text}'"),
            Self::Symbol(symbol) => write!(formatter, "'{symbol}'"),
        }
    }
}

pub struct Lexer<'a> {
    rest: &'a str,
}

impl<'a> Lexer<'a> {
    pub fn new(text: &'a str) -> Self {
        Self { rest: text }
    }

    pub fn tokens(mut self) -> ParseResult<Vec<Token>> {
        let mut tokens = Vec::new();
        loop {
            self.rest = self.rest.trim_start();
            let Some(first) = self.rest.chars().next() else {
                return Ok(tokens);
            };
            tokens.push(match first {
                '\'' => Token::Text(self.quoted('\'')?),
                '"' => Token::QuotedName(self.quoted('"')?),
                ',' | ';' | '(' | ')' | '?' => {
                    self.rest = &self.rest[1..];
                    Token::Symbol(first)
                }
                '-' | '0'..='9' => self.number()?,
                _ if first.is_ascii_alphabetic() || first == '_' => {
                    let word = self.take_while(|character| {
                        character.is_ascii_alphanumeric() || character == '_'
                    });
                    if self.rest.starts_with('\'') {
                        Token::Prefixed(word.to_owned(), self.quoted('\'')?)
                    } else {
                        Token::Word(word.to_owned())
                    }
                }
                _ => return Err(SyntaxError(format!("unexpected character '{first}'"))),
            });
        }
    }

    fn take_while(&mut self, accept: impl Fn(char) -> bool) -> &'a str {
        let end = self
            .rest
            .find(|character| !accept(character))
            .unwrap_or(self.rest.len());
        let (taken, rest) = self.rest.split_at(end);
        self.rest = rest;
        taken
    }

    /// Reads up to the closing quote, a doubled quote stands for itself.
    fn quoted(&mut self, quote: char) -> ParseResult<String> {
        let mut text = String::new();
        let mut characters = self.rest.char_indices().skip(1).peekable();
        while let Some((index, character)) = characters.next() {
            if character != quote {
                text.push(character);
            } else if characters.next_if(|(_, next)| *next == quote).is_some() {
                text.push(quote);
            } else {
                self.rest = &self.rest[index + 1..];
                return Ok(text);
            }
        }
        Err(SyntaxError(format!("missing closing {quote}")))
    }

    fn number(&mut self) -> ParseResult<Token> {
        let start = self.rest;
        self.rest = start.strip_prefix('-').unwrap_or(start);
        let digits = self.take_while(|character| character.is_ascii_digit());
        if digits.is_empty() {
            return Err(SyntaxError("expected digits after '-'".to_owned()));
        }
        if let Some(fraction) = self.rest.strip_prefix('.') {
            self.rest = fraction;
            self.take_while(|character| character.is_ascii_digit());
        }
        if let Some(exponent) = self.rest.strip_prefix(['e', 'E']) {
            self.rest = exponent.strip_prefix(['-', '+']).unwrap_or(exponent);
            if self
                .take_while(|character| character.is_ascii_digit())
                .is_empty()
            {
                return Err(SyntaxError("expected digits in the exponent".to_owned()));
            }
        }
        Ok(Token::Number(
            start[..start.len() - self.rest.len()].to_owned(),
        ))
    }
}

/// Counts the `?` outside of quotes and comments.
pub fn count_parameter_markers(sql: &str) -> usize {
    let mut count = 0;
    let mut characters = sql.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '?' => count += 1,
            '\'' | '"' => {
                characters.by_ref().find(|next| *next == character);
            }
            '-' if characters.peek() == Some(&'-') => {
                characters.by_ref().find(|next| *next == '\n');
            }
            '/' if characters.next_if_eq(&'*').is_some() => {
                let mut previous = ' ';
                for next in characters.by_ref() {
                    if previous == '*' && next == '/' {
                        break;
                    }
                    previous = next;
                }
            }
            _ => {}
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(text: &str) -> Vec<Token> {
        Lexer::new(text).tokens().unwrap()
    }

    #[test]
    fn quotes_are_doubled() {
        assert_eq!(tokens("'it''s'"), [Token::Text("it's".to_owned())]);
        assert_eq!(tokens("\"a\"\"b\""), [Token::QuotedName("a\"b".to_owned())]);
        assert_eq!(tokens("''''"), [Token::Text("'".to_owned())]);
        assert!(Lexer::new("'open").tokens().is_err());
    }

    #[test]
    fn numbers_keep_their_text() {
        assert_eq!(tokens("-1.50"), [Token::Number("-1.50".to_owned())]);
        assert_eq!(tokens("1e-7"), [Token::Number("1e-7".to_owned())]);
        assert!(Lexer::new("-x").tokens().is_err());
        assert!(Lexer::new("1e").tokens().is_err());
    }

    #[test]
    fn prefixes_belong_to_the_string() {
        let expected = [
            Token::Prefixed("x".to_owned(), "00ff".to_owned()),
            Token::Symbol(','),
            Token::Word("x".to_owned()),
            Token::Text("a".to_owned()),
        ];
        assert_eq!(tokens("x'00ff', x 'a'"), expected);
    }

    #[test]
    fn markers_in_quotes_and_comments_do_not_count() {
        assert_eq!(count_parameter_markers("INSERT INTO t VALUES (?, ?)"), 2);
        assert_eq!(
            count_parameter_markers("SELECT '?', \"?\", ? -- ?\n, ? /* ? */"),
            2
        );
        assert_eq!(count_parameter_markers("SELECT 1 - 2 / ?"), 1);
        assert_eq!(count_parameter_markers(""), 0);
    }
}
