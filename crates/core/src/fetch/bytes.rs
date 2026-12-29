use duckdb_neo::{
    Error, Result,
    types::BlobValue,
    vector::{Unknown, Vector},
};
use odbc_defs::*;

use super::{ColumnFetcher, Source, Values, invalid_length, text::is_truncated, try_resize};

const FIRST_PART_BYTES: usize = 8192;

/// Fetches binary data of any length.
pub struct BlobFetcher {
    index: SQLUSMALLINT,
    values: Values<Vec<u8>>,
}

impl BlobFetcher {
    pub fn new(index: SQLUSMALLINT) -> Self {
        Self {
            index,
            values: Values::new(),
        }
    }

    /// Appends the value to the collected ones. Returns `false` for NULL.
    fn read(&mut self, source: Source<'_>) -> Result<bool> {
        let Source {
            statement,
            query,
            quirks,
        } = source;
        let start = self.values.buffer.len();
        self.values.buffer.resize(start + FIRST_PART_BYTES, 0);
        // SAFETY: the type has no fixed size.
        let part =
            unsafe { statement.data(self.index, SQL_C_BINARY, &mut self.values.buffer[start..]) }.map_err(|ret| {
                let index = self.index;
                let what = format!("'SQLGetData' for VARBINARY failed, column index: {index}, query: '{query}'");
                statement.error(what, ret)
            })?;

        if !is_truncated(source, part) {
            if part.length == SQL_NULL_DATA {
                self.values.buffer.truncate(start);
                return Ok(false);
            }
            let length = self.length(part.length, query)?;
            try_resize(&mut self.values.buffer, start.saturating_add(length))?;
        } else if quirks.var_len_data_single_part {
            self.read_again(source, start, part.length)?;
        } else if part.length != SQL_NO_TOTAL {
            self.read_tail(source, start, part.length)?;
        } else {
            self.read_parts(source, start)?;
        }
        Ok(true)
    }

    /// Reads the rest of a value whose length is known.
    fn read_tail(&mut self, source: Source<'_>, start: usize, byte_len: SQLLEN) -> Result<()> {
        let Source { statement, query, .. } = source;
        let head = self.values.buffer.len() - start;
        let length = self.length(byte_len, query)?;
        let expected = length
            .checked_sub(head)
            .ok_or_else(|| invalid_length("VARBINARY", byte_len, self.index, query))?;

        try_resize(&mut self.values.buffer, start.saturating_add(length))?;
        // SAFETY: the type has no fixed size.
        let part = unsafe { statement.data(self.index, SQL_C_BINARY, &mut self.values.buffer[start + head..]) }
            .map_err(|ret| {
                let index = self.index;
                let what = format!("'SQLGetData' tail for VARBINARY failed, column index: {index}, query: '{query}'");
                statement.error(what, ret)
            })?;
        if part.length != expected as SQLLEN {
            return Err(Error::invalid_input(format!(
                "'SQLGetData' for VARBINARY failed due to inconsistent tail length reported by the driver, column \
                 index: {}, query: '{query}', return: {}, head length: {head}, tail length expected: {expected}, \
                 actual: {}",
                self.index,
                SQLRETURN::from(part.with_info),
                part.length
            )));
        }
        Ok(())
    }

    /// Reads the rest of a value whose length is unknown, in parts of growing size.
    fn read_parts(&mut self, source: Source<'_>, start: usize) -> Result<()> {
        let Source { statement, query, .. } = source;
        for number in 1.. {
            let written = self.values.buffer.len() - start;
            try_resize(&mut self.values.buffer, start + written * 2)?;
            // SAFETY: the type has no fixed size.
            let part = unsafe { statement.data(self.index, SQL_C_BINARY, &mut self.values.buffer[start + written..]) }
                .map_err(|ret| {
                    let diagnostics = statement.diagnostics();
                    Error::invalid_input(format!(
                        "'SQLGetData' multi for VARBINARY failed, read number: {number} column index: {}, query: \
                         '{query}', return: {ret}, prev written: {written}, diagnostics: '{diagnostics}'",
                        self.index
                    ))
                })?;
            if !is_truncated(source, part) {
                let length = self.length(part.length, query)?;
                try_resize(&mut self.values.buffer, (start + written).saturating_add(length))?;
                return Ok(());
            }
        }
        unreachable!("the buffer cannot grow forever")
    }

    /// Reads the value from its start into a buffer of the right size.
    fn read_again(&mut self, source: Source<'_>, start: usize, byte_len: SQLLEN) -> Result<()> {
        let Source { statement, query, .. } = source;
        let length = self.length(byte_len, query)?;
        try_resize(&mut self.values.buffer, start.saturating_add(length))?;
        // SAFETY: the type has no fixed size.
        let part =
            unsafe { statement.data(self.index, SQL_C_BINARY, &mut self.values.buffer[start..]) }.map_err(|ret| {
                let what = format!(
                    "'SQLGetData' single part for VARBINARY tail failed, column index: {}, query: '{query}'",
                    self.index
                );
                statement.error(what, ret)
            })?;
        if part.length != byte_len {
            return Err(Error::invalid_input(format!(
                "'SQLGetData' single part for VARBIANRY failed due to inconsistent part length reported by the driver, \
                 column index: {}, query: '{query}', return: {}, first read length: {byte_len}, actual: {}",
                self.index,
                SQLRETURN::from(part.with_info),
                part.length
            )));
        }
        Ok(())
    }

    fn length(&self, byte_len: SQLLEN, query: &str) -> Result<usize> {
        usize::try_from(byte_len).map_err(|_| invalid_length("VARBINARY", byte_len, self.index, query))
    }
}

impl ColumnFetcher for BlobFetcher {
    fn reset(&mut self) {
        self.values = Values::new();
    }

    fn fetch(&mut self, source: Source<'_>) -> Result<()> {
        let end = self.read(source)?.then_some(self.values.buffer.len());
        self.values.ends.push(end);
        Ok(())
    }

    fn write(&mut self, vector: Vector<'_, Unknown>) -> Result<()> {
        let mut vector = vector.cast::<BlobValue>()?;
        vector.set_size(self.values.ends.len())?;
        let mut writer = vector.writer()?;
        for (row, range) in self.values.ranges().enumerate() {
            writer.set_option(row, range.map(|range| &self.values.buffer[range]))?;
        }
        self.values = Values::new();
        Ok(())
    }
}
