//! Runs the SQL logic tests in `test/sql`, like DuckDB's own runner does, but against the DuckDB library that
//! duckdb-neo downloads. Only the directives those files use are supported.

use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use duckdb_neo::{
    DuckDBType, Parameters, QueryParameter, Result as DuckDBResult,
    connection::Connection,
    instance::Instance,
    logical_type::{LogicalType, LogicalTypeID},
    value::Value,
};

use crate::common::{Dbms, open_instance, project_root, report_skipped};

const THREADS: usize = 8;

#[derive(Debug, Clone, PartialEq)]
enum Command {
    /// Skip the file unless the extension is there.
    Require(String),
    /// Skip the file unless the variable is set.
    RequireEnv(String),
    Statement {
        sql: String,
        /// The text an error must contain, or `None` when the statement must succeed.
        error: Option<String>,
    },
    Query {
        sql: String,
        columns: usize,
        expected: Vec<String>,
    },
    Loop {
        variable: String,
        values: Vec<String>,
        concurrent: bool,
        body: Vec<Step>,
    },
}

#[derive(Debug, Clone, PartialEq)]
struct Step {
    line: usize,
    /// `variable=value` that must hold for the step to run.
    only_if: Option<(String, String)>,
    command: Command,
}

struct Lines<'t> {
    lines: Vec<&'t str>,
    next: usize,
}

impl<'t> Lines<'t> {
    fn take(&mut self) -> Option<&'t str> {
        let line = self.lines.get(self.next)?;
        self.next += 1;
        Some(line.trim_end_matches('\r'))
    }

    /// The lines up to an empty one or, if `stops` is given, up to that one.
    fn block(&mut self, stops: Option<&str>) -> (Vec<&'t str>, bool) {
        let mut block = Vec::new();
        while let Some(line) = self.take() {
            if Some(line) == stops {
                return (block, true);
            }
            if line.is_empty() {
                break;
            }
            block.push(line);
        }
        (block, false)
    }

    fn sql(&mut self) -> (String, bool) {
        let (lines, has_result) = self.block(Some("----"));
        (lines.join("\n"), has_result)
    }

    fn steps(&mut self, inside_loop: bool) -> Result<Vec<Step>, String> {
        let mut steps = Vec::new();
        let mut only_if = None;
        while let Some(text) = self.take() {
            let line = self.next;
            if text.is_empty() || text.starts_with('#') {
                continue;
            }
            let words: Vec<&str> = text.split_whitespace().collect();
            let command = match words.as_slice() {
                ["endloop"] if inside_loop => return Ok(steps),
                ["onlyif", condition] => {
                    let (variable, value) = condition.split_once('=').ok_or(format!("line {line}: {text}"))?;
                    only_if = Some((variable.to_owned(), value.to_owned()));
                    continue;
                }
                ["require", extension] => Command::Require((*extension).to_owned()),
                ["require-env", variable] => Command::RequireEnv((*variable).to_owned()),
                ["statement", expectation @ ("ok" | "error")] => {
                    let (sql, has_result) = self.sql();
                    let result = if has_result { self.block(None).0 } else { Vec::new() };
                    Command::Statement {
                        sql,
                        error: (*expectation == "error").then(|| result.join("\n")),
                    }
                }
                ["query", columns] => {
                    let (sql, has_result) = self.sql();
                    if !has_result {
                        return Err(format!("line {line}: a query without a result"));
                    }
                    Command::Query {
                        sql,
                        columns: columns.len(),
                        expected: self.block(None).0.into_iter().map(str::to_owned).collect(),
                    }
                }
                [kind @ ("loop" | "concurrentloop"), variable, start, end] => {
                    let bound = |text: &str| text.parse::<i64>().map_err(|error| format!("line {line}: {error}"));
                    Command::Loop {
                        variable: (*variable).to_owned(),
                        values: (bound(start)?..bound(end)?).map(|value| value.to_string()).collect(),
                        concurrent: *kind == "concurrentloop",
                        body: self.steps(true)?,
                    }
                }
                ["foreach", variable, values @ ..] => Command::Loop {
                    variable: (*variable).to_owned(),
                    values: values.iter().map(|value| (*value).to_owned()).collect(),
                    concurrent: false,
                    body: self.steps(true)?,
                },
                _ => return Err(format!("line {line}: unknown directive '{text}'")),
            };
            steps.push(Step {
                line,
                only_if: only_if.take(),
                command,
            });
        }
        if inside_loop {
            return Err("a loop without an end".to_owned());
        }
        Ok(steps)
    }
}

fn parse(text: &str) -> Result<Vec<Step>, String> {
    let lines = text.lines().collect();
    Lines { lines, next: 0 }.steps(false)
}

enum Failure {
    /// The file does not apply, with the reason.
    Skip(String),
    Failed(String),
}

struct Runner<'c> {
    instance: &'c Instance,
    connection: &'c Connection,
    /// The values of loop variables and required environment variables.
    variables: HashMap<String, String>,
}

impl Runner<'_> {
    fn substitute(&self, text: &str) -> String {
        self.variables.iter().fold(text.to_owned(), |text, (name, value)| {
            text.replace(&format!("${{{name}}}"), value)
                .replace(&format!("{{{name}}}"), value)
        })
    }

    fn run(&mut self, steps: &[Step]) -> Result<(), Failure> {
        for step in steps {
            let applies = step
                .only_if
                .as_ref()
                .is_none_or(|(variable, value)| self.variables.get(variable) == Some(value));
            if !applies {
                continue;
            }
            self.run_command(&step.command).map_err(|failure| match failure {
                Failure::Failed(message) if !message.starts_with("line ") => {
                    Failure::Failed(format!("line {}: {message}", step.line))
                }
                failure => failure,
            })?;
        }
        Ok(())
    }

    fn run_command(&mut self, command: &Command) -> Result<(), Failure> {
        match command {
            Command::Require(extension) if extension == "odbc_scanner" => Ok(()),
            Command::Require(extension) => self
                .connection
                .execute(format!("LOAD {extension}"), Parameters::None)
                .map(drop)
                .map_err(|_| Failure::Skip(format!("requires the extension {extension}"))),
            Command::RequireEnv(variable) => {
                let value = env::var(variable).map_err(|_| Failure::Skip(format!("{variable} is not set")))?;
                self.variables.insert(variable.clone(), value);
                Ok(())
            }
            Command::Statement { sql, error } => self.run_statement(&self.substitute(sql), error.as_deref()),
            Command::Query { sql, columns, expected } => self.run_query(&self.substitute(sql), *columns, expected),
            Command::Loop {
                variable,
                values,
                concurrent: false,
                body,
            } => {
                for value in values {
                    self.variables.insert(variable.clone(), value.clone());
                    self.run(body)?;
                }
                self.variables.remove(variable);
                Ok(())
            }
            Command::Loop {
                variable,
                values,
                concurrent: true,
                body,
            } => self.run_concurrently(variable, values, body),
        }
    }

    /// Runs the body for each value on a thread and a connection of its own.
    fn run_concurrently(&self, variable: &str, values: &[String], body: &[Step]) -> Result<(), Failure> {
        let connections = values
            .iter()
            .map(|_| self.instance.connect())
            .collect::<DuckDBResult<Vec<_>>>()
            .map_err(|error| Failure::Failed(error.message))?;
        let instance = self.instance;
        thread::scope(|scope| {
            let threads: Vec<_> = values
                .iter()
                .zip(connections)
                .map(|(value, connection)| {
                    let mut variables = self.variables.clone();
                    variables.insert(variable.to_owned(), value.clone());
                    scope.spawn(move || {
                        let mut runner = Runner {
                            instance,
                            connection: &connection,
                            variables,
                        };
                        runner.run(body)
                    })
                })
                .collect();
            threads
                .into_iter()
                .try_for_each(|thread| thread.join().expect("a runner does not panic"))
        })
    }

    fn run_statement(&self, sql: &str, error: Option<&str>) -> Result<(), Failure> {
        let result = self.rows(sql);
        match (result, error) {
            (Ok(_), None) => Ok(()),
            (Err(error), None) => Err(Failure::Failed(format!("{sql}\nfailed: {}", error.message))),
            (Ok(_), Some(_)) => Err(Failure::Failed(format!("{sql}\nsucceeded, but must fail"))),
            (Err(error), Some(expected)) => {
                let expected = self.substitute(expected);
                if self.matches(&expected, &error.message, |expected, actual| actual.contains(expected)) {
                    return Ok(());
                }
                let actual = error.message;
                Err(Failure::Failed(format!(
                    "{sql}\nexpected error: {expected}\nactual error: {actual}"
                )))
            }
        }
    }

    fn run_query(&self, sql: &str, columns: usize, expected: &[String]) -> Result<(), Failure> {
        let rows = self
            .rows(sql)
            .map_err(|error| Failure::Failed(format!("{sql}\nfailed: {}", error.message)))?;
        let width = rows.first().map_or(columns, Vec::len);
        let mismatch = |what: &str| {
            let rows: Vec<String> = rows
                .iter()
                .map(|row| row.iter().map(|cell| cell.text.as_str()).collect::<Vec<_>>().join("\t"))
                .collect();
            Failure::Failed(format!(
                "{sql}\n{what}, expected:\n{}\nactual:\n{}",
                expected.join("\n"),
                rows.join("\n")
            ))
        };
        if width != columns {
            return Err(mismatch("another number of columns"));
        }

        // A line has the values of a row, or a single one.
        let is_row_wise = expected.len() == rows.len();
        let expected: Vec<&str> = if is_row_wise && columns > 1 {
            expected.iter().flat_map(|line| line.split('\t')).collect()
        } else {
            expected.iter().map(String::as_str).collect()
        };
        let actual: Vec<&Cell> = rows.iter().flatten().collect();
        if expected.len() != actual.len() {
            return Err(mismatch("another number of values"));
        }
        let differs = |(expected, actual): &(&str, &Cell)| {
            let expected = self.substitute(expected);
            !self.matches(&expected, &actual.text, |expected, _| actual.equals(expected))
        };
        match expected.into_iter().zip(actual).position(|pair| differs(&pair)) {
            Some(index) => Err(mismatch(&format!(
                "row {}, column {} differs",
                index / columns + 1,
                index % columns + 1
            ))),
            None => Ok(()),
        }
    }

    fn matches(&self, expected: &str, actual: &str, plain: impl Fn(&str, &str) -> bool) -> bool {
        let Some(pattern) = expected.strip_prefix("<REGEX>:") else {
            return plain(expected, actual);
        };
        let sql = "SELECT regexp_full_match($1::VARCHAR, $2::VARCHAR, 's')";
        let parameters: [&dyn QueryParameter; 2] = [&actual, &pattern];
        let matched = self
            .connection
            .query(sql, Parameters::positional(&parameters))
            .and_then(|mut result| {
                let chunk = result.next_chunk()?.expect("a row");
                chunk
                    .get_vector_at::<bool>(0)?
                    .reader()?
                    .get(0)
                    .map(|matched| matched == Some(&true))
            });
        matched.expect("a valid pattern")
    }

    fn rows(&self, sql: &str) -> DuckDBResult<Vec<Vec<Cell>>> {
        let varchar = String::logical_type(self.connection)?;
        let mut rows = Vec::new();
        for statement in self.connection.parse(sql)? {
            rows.clear();
            let mut result = statement?.query(self.connection, Parameters::None)?;
            while let Some(chunk) = result.next_chunk()? {
                for row in 0..chunk.row_count()? {
                    let cells = (0..chunk.col_count()).map(|column| {
                        let vector = chunk.get_vector_at::<duckdb_neo::vector::Unknown>(column)?;
                        Cell::new(
                            &vector.get_value_slow(row)?,
                            vector.logical_type(),
                            &varchar,
                            self.connection,
                        )
                    });
                    rows.push(cells.collect::<DuckDBResult<_>>()?);
                }
            }
        }
        Ok(rows)
    }
}

/// A value as the test files write it.
struct Cell {
    text: String,
    type_id: LogicalTypeID,
}

impl Cell {
    fn new(value: &Value, logical_type: &LogicalType, varchar: &LogicalType, link: &Connection) -> DuckDBResult<Self> {
        let text = if value.is_null()? {
            "NULL".to_owned()
        } else {
            let text = value.cast(link, varchar)?.get::<String>()?.unwrap_or_default();
            if text.is_empty() {
                "(empty)".to_owned()
            } else {
                text.replace('\0', "\\0")
            }
        };
        Ok(Self {
            text,
            type_id: logical_type.id()?,
        })
    }

    fn equals(&self, expected: &str) -> bool {
        if self.text == expected {
            return true;
        }
        match self.type_id {
            LogicalTypeID::Boolean => matches!((self.text.as_str(), expected), ("true", "1") | ("false", "0")),
            LogicalTypeID::Float | LogicalTypeID::Double | LogicalTypeID::Decimal => {
                match (self.text.parse::<f64>(), expected.parse::<f64>()) {
                    (Ok(actual), Ok(expected)) => (actual - expected).abs() <= expected.abs() * 1e-6,
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

fn run_file(path: &Path) -> Result<(), Failure> {
    let failed = |message: String| Failure::Failed(message);
    let text = fs::read_to_string(path).map_err(|error| failed(error.to_string()))?;
    let steps = parse(&text).map_err(failed)?;
    let (instance, connection) = open_instance().map_err(|error| failed(error.message))?;

    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let directory = env::temp_dir().join(format!("odbc_scanner_{}_{name}", std::process::id()));
    fs::create_dir_all(&directory).map_err(|error| failed(error.to_string()))?;
    let mut runner = Runner {
        instance: &instance,
        connection: &connection,
        variables: HashMap::from([(
            "TEST_DIR".to_owned(),
            directory.display().to_string().replace('\\', "/"),
        )]),
    };
    let result = runner.run(&steps);
    let _ = fs::remove_dir_all(&directory);
    result
}

/// Runs files in parallel and fails with the messages of all that failed.
fn run_files(files: &[PathBuf]) {
    let root = project_root();
    // The files name their data relative to the root.
    env::set_current_dir(&root).expect("the root exists");
    let next = AtomicUsize::new(0);
    let failures = Mutex::new(Vec::new());
    thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let name = path.strip_prefix(&root).unwrap_or(path).display();
                    match run_file(path) {
                        Ok(()) => {}
                        Err(Failure::Skip(reason)) => report_skipped(&format!("{name}: {reason}")),
                        Err(Failure::Failed(message)) => {
                            failures.lock().expect("no panics").push(format!("{name}, {message}"));
                        }
                    }
                }
            });
        }
    });
    let failures = failures.into_inner().expect("no panics");
    assert!(
        failures.is_empty(),
        "{} of {} files failed:\n\n{}",
        failures.len(),
        files.len(),
        failures.join("\n\n")
    );
}

/// The test files of a directory. `SQL_FILES` limits them to paths that contain its text.
fn test_files(directory: &str) -> Vec<PathBuf> {
    let filter = env::var("SQL_FILES").unwrap_or_default();
    let entries = fs::read_dir(project_root().join("test/sql").join(directory)).expect("the directory exists");
    let mut files: Vec<PathBuf> = entries
        .map(|entry| entry.expect("a readable directory").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "test"))
        .filter(|path| path.to_string_lossy().contains(&filter))
        .collect();
    files.sort();
    files
}

#[test]
fn any_database() {
    run_files(&test_files(""));
}

#[test]
fn mock_driver() {
    run_files(&test_files("mock"));
}

#[test]
fn configured_database() {
    let directory = match Dbms::configured() {
        None => return report_skipped("ODBC_CONN_STRING is not set"),
        Some(dbms) => dbms.test_directory(),
    };
    run_files(&test_files(directory));
}

#[test]
fn every_file_parses() {
    let root = project_root().join("test/sql");
    let directories = fs::read_dir(&root).expect("the directory exists");
    for entry in directories {
        let path = entry.expect("a readable directory").path();
        if path.is_dir() {
            let directory = path.file_name().expect("a name").to_string_lossy();
            for file in test_files(&directory) {
                let text = fs::read_to_string(&file).expect("a readable file");
                let steps = parse(&text).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
                assert!(!steps.is_empty(), "{} has no tests", file.display());
            }
        }
    }
}

#[test]
fn parses_directives() {
    let text = "# comment\nrequire-env A\n\nforeach x a b\n\nonlyif x=a\nquery II\nSELECT 1,\n2\n----\n1\t2\n\nendloop\n\n\
                statement error\nSELECT\n----\nParser Error\nmore\n";
    let steps = parse(text).unwrap();
    assert_eq!(steps.len(), 3);
    let Command::Loop { values, body, .. } = &steps[1].command else {
        panic!("{steps:?}")
    };
    assert_eq!(values, &["a", "b"]);
    assert_eq!(body[0].only_if, Some(("x".to_owned(), "a".to_owned())));
    assert_eq!(
        body[0].command,
        Command::Query {
            sql: "SELECT 1,\n2".to_owned(),
            columns: 2,
            expected: vec!["1\t2".to_owned()],
        }
    );
    assert_eq!(
        steps[2].command,
        Command::Statement {
            sql: "SELECT".to_owned(),
            error: Some("Parser Error\nmore".to_owned()),
        }
    );
    assert!(parse("loop i 0 2\nstatement ok\nSELECT 1\n").is_err());
    assert!(parse("query I\nSELECT 1\n").is_err());
    assert!(parse("nonsense\n").is_err());
}
