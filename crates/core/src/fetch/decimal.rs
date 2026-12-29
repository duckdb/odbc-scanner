use duckdb_neo::{
    Error, Result,
    types::{DecimalSignature, HugeDecimal, LongDecimal, ShortDecimal, WordDecimal},
    vector::{Unknown, Vector},
};
use odbc_defs::*;

use super::{ColumnFetcher, Place, Source, fixed::Bound, write_values};
use crate::{
    column::OdbcType,
    decimal::{Misfit, NotANumber, Number},
};

const TEXT_CAPACITY: usize = 512;
/// The driver ends each part with a NUL.
const MAX_TEXT_PART: usize = TEXT_CAPACITY - 1;
/// The characters of a value that error messages show.
const SHOWN_TEXT_LENGTH: usize = 128;

/// Fetches DECIMAL values as structs or as text. Values are never rounded or cut to fit the column.
pub struct DecimalFetcher {
    place: Place,
    signature: DecimalSignature,
    exceeds_numeric_struct: bool,
    bound: Box<Bound<SQL_NUMERIC_STRUCT>>,
    text_part: Box<[u8; TEXT_CAPACITY]>,
    /// Unscaled values.
    rows: Vec<Option<i128>>,
}

/// What a call returned of a value that is read as text.
enum TextPart {
    Null,
    /// The buffer is full, and the driver has more.
    More,
    /// The rest of the value has this many characters.
    Last(usize),
}

impl DecimalFetcher {
    pub fn new(place: Place, odbc_type: &OdbcType) -> Self {
        Self {
            place,
            signature: odbc_type.decimal,
            exceeds_numeric_struct: odbc_type.exceeds_numeric_struct(),
            bound: Box::default(),
            text_part: Box::new([0; TEXT_CAPACITY]),
            rows: Vec::new(),
        }
    }

    fn is_text(&self, source: Source<'_>) -> bool {
        source.quirks.decimal_columns_as_chars || self.exceeds_numeric_struct
    }

    fn struct_c_type(source: Source<'_>) -> SQLSMALLINT {
        if source.quirks.decimal_columns_as_ard_type {
            SQL_ARD_TYPE
        } else {
            SQL_C_NUMERIC
        }
    }

    /// The column in an error of a call that deals with structs.
    fn context(&self, source: Source<'_>) -> String {
        let Place { index, odbc_type } = &self.place;
        format!(
            "C type: {SQL_C_NUMERIC}, column index: {index}, column type: {odbc_type},  query: '{}'",
            source.query
        )
    }

    /// Requests the precision and scale of the column. By default, drivers choose their own for structs.
    fn request_precision(&self, source: Source<'_>) -> Result<()> {
        let statement = source.statement;
        let descriptor = statement.row_descriptor().map_err(|ret| {
            let what = format!(
                "'SQLGetStmtAttr' for SQL_ATTR_APP_ROW_DESC failed, {}",
                self.context(source)
            );
            statement.error(what, ret)
        })?;
        let fields = [
            (SQL_DESC_TYPE, "SQL_DESC_TYPE", SQL_C_NUMERIC),
            (SQL_DESC_PRECISION, "SQL_DESC_PRECISION", self.signature.width.into()),
            (SQL_DESC_SCALE, "SQL_DESC_SCALE", self.signature.scale.into()),
        ];
        for (field, name, value) in fields {
            // SAFETY: the descriptor is the one of this statement.
            unsafe { statement.set_descriptor_field(descriptor, self.place.index, field, value) }.map_err(|ret| {
                let what = format!("'SQLSetDescField' for {name} failed, {}", self.context(source));
                statement.error(what, ret)
            })?;
        }
        Ok(())
    }

    fn read_struct(&self, source: Source<'_>) -> Result<Option<Number>> {
        let numeric = if source.quirks.enable_columns_binding {
            self.bound.read()
        } else {
            self.get_struct(source)?
        };
        Ok(numeric.map(|numeric| {
            // Without a requested scale, each value comes with its own.
            let scale = if source.quirks.decimal_columns_precision_through_ard {
                self.signature.scale.into()
            } else {
                numeric.scale.into()
            };
            Number::from_struct(&numeric, scale)
        }))
    }

    fn get_struct(&self, source: Source<'_>) -> Result<Option<SQL_NUMERIC_STRUCT>> {
        let Source { statement, query, .. } = source;
        let Place { index, odbc_type } = &self.place;
        let mut value = [SQL_NUMERIC_STRUCT::default()];
        // SAFETY: both types are fetched into a SQL_NUMERIC_STRUCT.
        let part = unsafe { statement.data(*index, Self::struct_c_type(source), &mut value) }
            .map_err(|ret| statement.error(format!("'SQLGetData' failed, {}", self.context(source)), ret))?;
        if part.length == SQL_NULL_DATA {
            return Ok(None);
        }
        // The struct is useless when the driver could not fit the value.
        if part.with_info && is_truncation(&statement.diagnostics().state) {
            return Err(Error::invalid_input(format!(
                "DECIMAL value fetched from the data source was truncated by the ODBC driver, it does not fit into \
                 SQL_NUMERIC_STRUCT, column index: {index}, column type: {odbc_type}, query: '{query}', diagnostics: \
                 '{}'. Use 'decimal_columns_as_chars=TRUE' option to fetch DECIMAL values as text, or cast this column \
                 in the remote query to a narrower DECIMAL type.",
                statement.diagnostics()
            )));
        }
        Ok(Some(value[0]))
    }

    /// Reads the value as text, in parts when it is long.
    fn read_text(&mut self, source: Source<'_>) -> Result<Option<String>> {
        let mut text = Vec::new();
        loop {
            match self.next_text_part(source, text.is_empty())? {
                TextPart::Null => return Ok(None),
                TextPart::More => text.extend_from_slice(&self.text_part[..MAX_TEXT_PART]),
                TextPart::Last(length) => {
                    text.extend_from_slice(&self.text_part[..length]);
                    break;
                }
            }
        }
        Ok(Some(String::from_utf8(text).unwrap_or_else(|error| {
            String::from_utf8_lossy(error.as_bytes()).into_owned()
        })))
    }

    fn next_text_part(&mut self, source: Source<'_>, is_first: bool) -> Result<TextPart> {
        let Source {
            statement,
            query,
            quirks,
        } = source;
        let Place { index, odbc_type } = &self.place;
        // SAFETY: the type has no fixed size.
        let part = match unsafe { statement.data(*index, SQL_C_CHAR, &mut self.text_part[..]) } {
            Ok(part) => part,
            Err(SQL_NO_DATA) if !is_first => return Ok(TextPart::Last(0)),
            Err(ret) => {
                let diagnostics = statement.diagnostics();
                return Err(Error::invalid_input(format!(
                    "'SQLGetData' for DECIMAL VARCHAR failed, column index: {index}, query: '{query}', column type: \
                     {odbc_type},  return: {ret}, diagnostics: '{diagnostics}'"
                )));
            }
        };
        if part.length == SQL_NULL_DATA {
            return Ok(TextPart::Null);
        }

        let has_more = part.with_info && (part.length == SQL_NO_TOTAL || part.length > MAX_TEXT_PART as SQLLEN);
        if has_more && quirks.var_len_data_single_part {
            return Err(Error::invalid_input(format!(
                "DECIMAL value fetched as text is longer than {MAX_TEXT_PART} characters and the driver does not \
                 support reading it in parts, column index: {index}, query: '{query}', column type: {odbc_type}"
            )));
        }
        if has_more {
            return Ok(TextPart::More);
        }
        match usize::try_from(part.length) {
            Ok(length @ ..=MAX_TEXT_PART) => Ok(TextPart::Last(length)),
            _ => Err(Error::invalid_input(format!(
                "'SQLGetData' for DECIMAL VARCHAR returned invalid length: {}, column index: {index}, query: \
                 '{query}', column type: {odbc_type}",
                part.length
            ))),
        }
    }

    fn misfit(&self, source: Source<'_>, reason: &str, value: &str) -> Error {
        let DecimalSignature { width, scale } = self.signature;
        let Place { index, odbc_type } = &self.place;
        let shown = &value[..value.floor_char_boundary(SHOWN_TEXT_LENGTH)];
        let ellipsis = if shown.len() < value.len() { "..." } else { "" };
        Error::invalid_input(format!(
            "DECIMAL value fetched from the data source cannot be represented as DECIMAL({width},{scale}) without \
             changing it: {reason}, value: '{shown}{ellipsis}', column index: {index}, column type: {odbc_type}, \
             query: '{}'. Cast this column in the remote query to a DECIMAL type that DuckDB can hold, or to a \
             character type to fetch it as VARCHAR.",
            source.query
        ))
    }
}

/// String data right truncated, fractional truncation, numeric value out of range.
fn is_truncation(state: &str) -> bool {
    matches!(state, "01004" | "01S07" | "22003")
}

impl ColumnFetcher for DecimalFetcher {
    unsafe fn bind(&mut self, source: Source<'_>) -> Result<()> {
        if self.exceeds_numeric_struct {
            return Ok(());
        }
        if source.quirks.decimal_columns_precision_through_ard {
            self.request_precision(source)?;
        }
        if !source.quirks.enable_columns_binding || self.is_text(source) {
            return Ok(());
        }

        let binding = self.bound.binding(Self::struct_c_type(source));
        // SAFETY: the box keeps the value and the indicator in place for as long as the caller keeps the fetcher.
        unsafe { source.statement.bind_column(self.place.index, binding) }.map_err(|ret| {
            let what = format!("'SQLBindCol' failed, {}", self.context(source));
            source.statement.error(what, ret)
        })
    }

    fn reset(&mut self) {
        self.rows.clear();
    }

    fn fetch(&mut self, source: Source<'_>) -> Result<()> {
        let (number, text) = if self.is_text(source) {
            let text = self.read_text(source)?;
            let number = text
                .as_ref()
                .map(|text| {
                    text.parse()
                        .map_err(|NotANumber| self.misfit(source, "value is not a finite decimal number", text))
                })
                .transpose()?;
            (number, text)
        } else {
            (self.read_struct(source)?, None)
        };

        let DecimalSignature { width, scale } = self.signature;
        let value = number
            .map(|number| {
                number.to_unscaled(width, scale).map_err(|misfit: Misfit| {
                    let text = text.unwrap_or_else(|| number.to_string());
                    self.misfit(source, misfit.reason(), &text)
                })
            })
            .transpose()?;
        self.rows.push(value);
        Ok(())
    }

    fn write(&mut self, vector: Vector<'_, Unknown>) -> Result<()> {
        let values = self.rows.drain(..);
        // The values were checked to fit the precision, which decides about the storage.
        match self.signature.width {
            ..=4 => write_values(
                vector,
                values.map(|value| value.map(|value| ShortDecimal(value as i16))),
            ),
            5..=9 => write_values(vector, values.map(|value| value.map(|value| WordDecimal(value as i32)))),
            10..=18 => write_values(vector, values.map(|value| value.map(|value| LongDecimal(value as i64)))),
            _ => write_values(vector, values.map(|value| value.map(HugeDecimal))),
        }
    }
}
