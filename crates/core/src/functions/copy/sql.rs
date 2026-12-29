//! The statements `odbc_copy` sends to the data source.

use duckdb_neo::Result;

use super::{options::CopyOptions, source::SourceColumn, type_mapping::column_type};

impl SourceColumn {
    fn quoted_name(&self, options: &CopyOptions) -> String {
        let quotes = &options.column_quotes;
        format!("{quotes}{}{quotes}", self.name)
    }

    fn column_type(&self, options: &CopyOptions) -> Result<String> {
        column_type(&options.column_types, self.type_id, self.decimal)
    }
}

pub fn create_table_statement(options: &CopyOptions, columns: &[SourceColumn]) -> Result<String> {
    let definitions: Vec<String> = columns
        .iter()
        .map(|column| {
            Ok(format!(
                "    {} {}",
                column.quoted_name(options),
                column.column_type(options)?
            ))
        })
        .collect::<Result<_>>()?;
    Ok(format!("CREATE TABLE {} (\n{})", options.table, lines(&definitions)))
}

/// The statement that inserts `rows` rows, with a parameter for each value.
pub fn insert_statement(options: &CopyOptions, columns: &[SourceColumn], rows: usize) -> Result<String> {
    if !options.batch_query.is_empty() {
        let is_single = rows == 1 && !options.single_query.is_empty();
        return Ok(if is_single {
            options.single_query.clone()
        } else {
            options.batch_query.clone()
        });
    }

    let names: Vec<String> = columns.iter().map(|column| column.quoted_name(options)).collect();
    if options.use_insert_all && rows > 1 {
        Ok(insert_all(options, &names, rows))
    } else if options.use_insert_union && rows > 1 {
        insert_union(options, columns, &names, rows)
    } else {
        Ok(insert_values(options, &names, rows))
    }
}

fn insert_values(options: &CopyOptions, names: &[String], rows: usize) -> String {
    format!(
        "INSERT INTO {} (\n{}) VALUES\n{}",
        options.table,
        lines(names),
        vec![parameters(names.len()); rows].join(",\n")
    )
}

fn insert_all(options: &CopyOptions, names: &[String], rows: usize) -> String {
    let into = format!(
        "INTO {} ({}) VALUES {}\n",
        options.table,
        names.join(","),
        parameters(names.len())
    );
    let from = match options.dummy_table.as_str() {
        "" => String::new(),
        table => format!(" FROM {table}"),
    };
    format!("INSERT ALL\n{}SELECT 1{from}", into.repeat(rows))
}

fn insert_union(options: &CopyOptions, columns: &[SourceColumn], names: &[String], rows: usize) -> Result<String> {
    let values: Vec<String> = columns
        .iter()
        .zip(names)
        .map(|(column, name)| Ok(format!("CAST (? AS {}) AS {name}", column.column_type(options)?)))
        .collect::<Result<_>>()?;
    let mut select = values.join(", ");
    if !select.is_empty() {
        select.push(' ');
    }

    let from = match options.dummy_table.as_str() {
        "" => String::new(),
        table => format!("FROM {table}"),
    };

    let selects = vec![format!("SELECT {select}{from}\n"); rows].join("UNION ALL\n");
    Ok(format!(
        "INSERT INTO {} SELECT * FROM (\n{selects}) AS a",
        options.table
    ))
}

/// The parameters for a row.
fn parameters(count: usize) -> String {
    format!("({})", vec!["?"; count].join(","))
}

/// A list with an item per line.
fn lines(items: &[String]) -> String {
    let mut lines = items.join(",\n");
    if !items.is_empty() {
        lines.push('\n');
    }
    lines
}
