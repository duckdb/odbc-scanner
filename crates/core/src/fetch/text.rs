use duckdb_neo::{
    Error, Result,
    vector::{Unknown, Vector},
};
use odbc_defs::*;

use super::{ColumnFetcher, Source, TRUNCATED, Values, invalid_length, try_resize};
use crate::odbc::{DataPart, wide::narrow};

const UNIT: usize = size_of::<SQLWCHAR>();
const FIRST_PART_UNITS: usize = 4096;

/// Fetches text of any length.
pub struct TextFetcher {
    index: SQLUSMALLINT,
    values: Values<String>,
    /// Kept between rows for its allocation.
    buffer: Vec<SQLWCHAR>,
}

impl TextFetcher {
    pub fn new(index: SQLUSMALLINT) -> Self {
        Self {
            index,
            values: Values::new(),
            buffer: Vec::new(),
        }
    }

    /// Reads the value into the buffer. Returns its length in code units, or `None` for NULL.
    fn read(&mut self, source: Source<'_>) -> Result<Option<usize>> {
        let Source {
            statement,
            query,
            quirks,
        } = source;
        self.buffer.clear();
        self.buffer.resize(FIRST_PART_UNITS, 0);
        // SAFETY: the type has no fixed size.
        let part = unsafe { statement.data(self.index, SQL_C_WCHAR, &mut self.buffer) }.map_err(|ret| {
            let what = format!(
                "'SQLGetData' for VARCHAR failed, column index: {}, query: '{query}'",
                self.index
            );
            statement.error(what, ret)
        })?;

        if !is_truncated(source, part) {
            if part.length == SQL_NULL_DATA {
                return Ok(None);
            }
            return self.complete(0, part.length, query).map(Some);
        }
        if quirks.var_len_data_single_part {
            self.read_again(source, part.length).map(Some)
        } else if part.length != SQL_NO_TOTAL {
            self.read_tail(source, part.length).map(Some)
        } else {
            self.read_parts(source).map(Some)
        }
    }

    /// Reads the rest of a value whose length is known.
    fn read_tail(&mut self, source: Source<'_>, byte_len: SQLLEN) -> Result<usize> {
        let Source { statement, query, .. } = source;
        // The driver ended the first part with a NUL.
        let head = self.buffer.len() - 1;
        let length = self.units(byte_len, query)?;
        let expected = length
            .checked_sub(head)
            .ok_or_else(|| invalid_length("VARCHAR", byte_len, self.index, query))?;

        try_resize(&mut self.buffer, length + 1)?;
        // SAFETY: the type has no fixed size.
        let part = unsafe { statement.data(self.index, SQL_C_WCHAR, &mut self.buffer[head..]) }.map_err(|ret| {
            let index = self.index;
            let what = format!("'SQLGetData' tail for VARCHAR failed, column index: {index}, query: '{query}'");
            statement.error(what, ret)
        })?;
        let actual = part.length / UNIT as SQLLEN;
        if actual != expected as SQLLEN {
            return Err(Error::invalid_input(format!(
                "'SQLGetData' for VARCHAR failed due to inconsistent tail length reported by the driver, column index: \
                 {}, query: '{query}', return: {}, head length: {expected}, actual: {actual}",
                self.index,
                SQLRETURN::from(part.with_info)
            )));
        }
        Ok(length)
    }

    /// Reads the rest of a value whose length is unknown, in parts of growing size.
    fn read_parts(&mut self, source: Source<'_>) -> Result<usize> {
        let Source { statement, query, .. } = source;
        for number in 1.. {
            let written = self.buffer.len() - 1;
            let doubled = self.buffer.len() * 2;
            try_resize(&mut self.buffer, doubled)?;
            // SAFETY: the type has no fixed size.
            let part =
                unsafe { statement.data(self.index, SQL_C_WCHAR, &mut self.buffer[written..]) }.map_err(|ret| {
                    let diagnostics = statement.diagnostics();
                    Error::invalid_input(format!(
                        "'SQLGetData' multi for VARCHAR failed, read number: {number} column index: {}, query: \
                         '{query}', return: {ret}, prev written: {written}, diagnostics: '{diagnostics}'",
                        self.index
                    ))
                })?;
            if !is_truncated(source, part) {
                return self.complete(written, part.length, query);
            }
        }
        unreachable!("the buffer cannot grow forever")
    }

    /// Reads the value from its start into a buffer of the right size.
    fn read_again(&mut self, source: Source<'_>, byte_len: SQLLEN) -> Result<usize> {
        let Source { statement, query, .. } = source;
        let length = self.units(byte_len, query)?;
        try_resize(&mut self.buffer, length + 1)?;
        // SAFETY: the type has no fixed size.
        let part = unsafe { statement.data(self.index, SQL_C_WCHAR, &mut self.buffer) }.map_err(|ret| {
            let what = format!(
                "'SQLGetData' single part for VARCHAR tail failed, column index: {}, query: '{query}'",
                self.index
            );
            statement.error(what, ret)
        })?;
        let (expected, actual) = (byte_len & !1, part.length - part.length % UNIT as SQLLEN);
        if actual != expected {
            return Err(Error::invalid_input(format!(
                "'SQLGetData' single part for VARCHAR failed due to inconsistent part length reported by the driver, \
                 column index: {}, query: '{query}', return: {}, first read length: {expected}, actual: {actual}",
                self.index,
                SQLRETURN::from(part.with_info)
            )));
        }
        Ok(length)
    }

    /// The length of a value whose last part follows `written` code units and has `byte_len` bytes.
    fn complete(&self, written: usize, byte_len: SQLLEN, query: &str) -> Result<usize> {
        let length = written + self.units(byte_len, query)?;
        // The driver cannot have written more than the buffer holds.
        if length > self.buffer.len() {
            return Err(invalid_length("VARCHAR", byte_len, self.index, query));
        }
        Ok(length)
    }

    /// The code units in `byte_len` bytes. Some drivers report odd sizes.
    fn units(&self, byte_len: SQLLEN, query: &str) -> Result<usize> {
        usize::try_from(byte_len)
            .map(|byte_len| byte_len / UNIT)
            .map_err(|_| invalid_length("VARCHAR", byte_len, self.index, query))
    }
}

impl ColumnFetcher for TextFetcher {
    fn reset(&mut self) {
        self.values = Values::new();
    }

    fn fetch(&mut self, source: Source<'_>) -> Result<()> {
        let end = self.read(source)?.map(|length| {
            self.values.buffer.push_str(&narrow(&self.buffer[..length]));
            self.values.buffer.len()
        });
        self.values.ends.push(end);
        Ok(())
    }

    fn write(&mut self, vector: Vector<'_, Unknown>) -> Result<()> {
        let mut vector = vector.cast::<String>()?;
        vector.set_size(self.values.ends.len())?;
        let mut writer = vector.writer()?;
        for (row, range) in self.values.ranges().enumerate() {
            writer.set_option(row, range.map(|range| &self.values.buffer[range]))?;
        }
        self.values = Values::new();
        Ok(())
    }
}

/// Whether the driver has more of the value than it returned.
pub(super) fn is_truncated(source: Source<'_>, part: DataPart) -> bool {
    part.with_info && source.statement.diagnostics().state == TRUNCATED
}
