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
    Ok(format!(
        "CREATE TABLE {} (\n{})",
        options.table,
        lines(&definitions)
    ))
}

/// The statement that inserts `rows` rows, with a parameter for each value.
pub fn insert_statement(
    options: &CopyOptions,
    columns: &[SourceColumn],
    rows: usize,
) -> Result<String> {
    if !options.batch_query.is_empty() {
        let is_single = rows == 1 && !options.single_query.is_empty();
        return Ok(if is_single {
            &options.single_query
        } else {
            &options.batch_query
        }
        .clone());
    }

    let table = &options.table;
    let names: Vec<String> = columns
        .iter()
        .map(|column| column.quoted_name(options))
        .collect();
    let row = format!("({})", vec!["?"; columns.len()].join(","));
    let dummy_table = &options.dummy_table;

    if options.use_insert_all && rows > 1 {
        let into = format!("INTO {table} ({}) VALUES {row}\n", names.join(","));
        let from = if dummy_table.is_empty() {
            String::new()
        } else {
            format!(" FROM {dummy_table}")
        };
        return Ok(format!("INSERT ALL\n{}SELECT 1{from}", into.repeat(rows)));
    }
    if options.use_insert_union && rows > 1 {
        let values: Vec<String> = columns
            .iter()
            .zip(&names)
            .map(|(column, name)| {
                Ok(format!(
                    "CAST (? AS {}) AS {name}",
                    column.column_type(options)?
                ))
            })
            .collect::<Result<_>>()?;
        // Each value ends with a space.
        let mut select = values.join(", ");
        if !select.is_empty() {
            select.push(' ');
        }
        let from = if dummy_table.is_empty() {
            String::new()
        } else {
            format!("FROM {dummy_table}")
        };
        let selects = vec![format!("SELECT {select}{from}\n"); rows].join("UNION ALL\n");
        return Ok(format!(
            "INSERT INTO {table} SELECT * FROM (\n{selects}) AS a"
        ));
    }
    Ok(format!(
        "INSERT INTO {table} (\n{}) VALUES\n{}",
        lines(&names),
        vec![row; rows].join(",\n")
    ))
}

/// A list with an item per line.
fn lines(items: &[String]) -> String {
    let mut lines = items.join(",\n");
    if !items.is_empty() {
        lines.push('\n');
    }
    lines
}
