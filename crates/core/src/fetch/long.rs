//! Fetching text and binary data of any length.

use std::ops::Range;

use duckdb_neo::{
    Error, Result,
    types::BlobValue,
    vector::{Unknown, Vector, WritableNativeElement},
};
use odbc_defs::*;

use super::{ColumnFetcher, Source};
use crate::odbc::{CallResult, DataPart, FetchTarget};

/// A kind of data that drivers return in parts when it does not fit the buffer.
trait LongData {
    type Unit: FetchTarget;

    const C_TYPE: SQLSMALLINT;
    const TYPE_NAME: &'static str;
    /// The name in the error about a value that is read again. One is misspelled, which callers can depend on.
    const TYPE_NAME_READ_AGAIN: &'static str;
    /// The units of the first part. Most values fit.
    const FIRST_PART: usize;
    /// The units that the driver adds at the end of each part.
    const TERMINATOR: usize;
    /// Whether a value is filled up with zeros, instead of refused, when the driver says that it is longer than the
    /// buffer although it returned all of it.
    const FILLS_UP: bool;

    /// The part of an error that compares the length of a value with the length of its tail.
    fn describe_lengths(head: usize, expected_tail: usize) -> String;
}

struct Text;

impl LongData for Text {
    type Unit = SQLWCHAR;

    const C_TYPE: SQLSMALLINT = SQL_C_WCHAR;
    const TYPE_NAME: &'static str = "VARCHAR";
    const TYPE_NAME_READ_AGAIN: &'static str = "VARCHAR";
    const FIRST_PART: usize = 4096;
    const TERMINATOR: usize = 1;
    const FILLS_UP: bool = false;

    fn describe_lengths(_head: usize, expected_tail: usize) -> String {
        format!("head length: {expected_tail}")
    }
}

struct Binary;

impl LongData for Binary {
    type Unit = u8;

    const C_TYPE: SQLSMALLINT = SQL_C_BINARY;
    const TYPE_NAME: &'static str = "VARBINARY";
    const TYPE_NAME_READ_AGAIN: &'static str = "VARBIANRY";
    const FIRST_PART: usize = 8192;
    const TERMINATOR: usize = 0;
    const FILLS_UP: bool = true;

    fn describe_lengths(head: usize, expected_tail: usize) -> String {
        format!("head length: {head}, tail length expected: {expected_tail}")
    }
}

/// Reads values into a buffer, one after another.
struct LongReader<D: LongData> {
    index: SQLUSMALLINT,
    buffer: Vec<D::Unit>,
    /// Where the current value starts in the buffer.
    start: usize,
}

impl<D: LongData> LongReader<D> {
    const UNIT: usize = size_of::<D::Unit>();

    fn new(index: SQLUSMALLINT) -> Self {
        Self {
            index,
            buffer: Vec::new(),
            start: 0,
        }
    }

    /// Appends the value of the current row to the buffer. Returns `false` for NULL, which appends nothing.
    fn read(&mut self, source: Source<'_>) -> Result<bool> {
        self.start = self.buffer.len();
        self.buffer.resize(self.start + D::FIRST_PART, D::Unit::default());
        let part = self
            .next_part(source, 0)
            .map_err(|ret| self.call_error(source, "", ret))?;

        if !source.is_truncated(part) {
            if part.length == SQL_NULL_DATA {
                self.buffer.truncate(self.start);
                return Ok(false);
            }
            self.complete(source, 0, part.length)?;
        } else if source.quirks.var_len_data_single_part {
            self.read_again(source, part.length)?;
        } else if part.length != SQL_NO_TOTAL {
            self.read_tail(source, part.length)?;
        } else {
            self.read_parts(source)?;
        }
        Ok(true)
    }

    /// Reads the rest of a value whose length is known.
    fn read_tail(&mut self, source: Source<'_>, byte_len: SQLLEN) -> Result<()> {
        let head = self.written();
        let length = self.units(source, byte_len)?;
        let expected = length
            .checked_sub(head)
            .ok_or_else(|| self.invalid_length(source, byte_len))?;

        self.resize(length + D::TERMINATOR)?;
        let part = self
            .next_part(source, head)
            .map_err(|ret| self.call_error(source, " tail", ret))?;

        let actual = part.length / Self::UNIT as SQLLEN;
        if actual != expected as SQLLEN {
            return Err(Error::invalid_input(format!(
                "'SQLGetData' for {} failed due to inconsistent tail length reported by the driver, column index: {}, \
                 query: '{}', return: {}, {}, actual: {actual}",
                D::TYPE_NAME,
                self.index,
                source.query,
                SQLRETURN::from(part.with_info),
                D::describe_lengths(head, expected)
            )));
        }
        self.resize(length)
    }

    /// Reads the rest of a value whose length is unknown, in parts of growing size.
    fn read_parts(&mut self, source: Source<'_>) -> Result<()> {
        for number in 1.. {
            let written = self.written();
            self.resize((written + D::TERMINATOR) * 2)?;
            let part = self.next_part(source, written).map_err(|ret| {
                Error::invalid_input(format!(
                    "'SQLGetData' multi for {} failed, read number: {number} column index: {}, query: '{}', return: \
                     {ret}, prev written: {written}, diagnostics: '{}'",
                    D::TYPE_NAME,
                    self.index,
                    source.query,
                    source.statement.diagnostics()
                ))
            })?;
            if !source.is_truncated(part) {
                return self.complete(source, written, part.length);
            }
        }
        unreachable!("the buffer cannot grow forever")
    }

    /// Reads the value from its start into a buffer of the right size.
    fn read_again(&mut self, source: Source<'_>, byte_len: SQLLEN) -> Result<()> {
        let length = self.units(source, byte_len)?;
        self.resize(length + D::TERMINATOR)?;
        let part = self.next_part(source, 0).map_err(|ret| {
            let what = format!(
                "'SQLGetData' single part for {} tail failed, column index: {}, query: '{}'",
                D::TYPE_NAME,
                self.index,
                source.query
            );
            source.statement.error(what, ret)
        })?;

        let whole_units = |byte_len: SQLLEN| byte_len - byte_len % Self::UNIT as SQLLEN;
        let (expected, actual) = (whole_units(byte_len), whole_units(part.length));
        if actual != expected {
            return Err(Error::invalid_input(format!(
                "'SQLGetData' single part for {} failed due to inconsistent part length reported by the driver, \
                 column index: {}, query: '{}', return: {}, first read length: {expected}, actual: {actual}",
                D::TYPE_NAME_READ_AGAIN,
                self.index,
                source.query,
                SQLRETURN::from(part.with_info)
            )));
        }
        self.resize(length)
    }

    /// Lets the driver write behind the first `written` units of the value.
    fn next_part(&mut self, source: Source<'_>, written: usize) -> CallResult<DataPart> {
        let buffer = &mut self.buffer[self.start + written..];
        // SAFETY: the type has no fixed size.
        unsafe { source.statement.data(self.index, D::C_TYPE, buffer) }
    }

    /// The units of the value in a buffer that the driver filled.
    fn written(&self) -> usize {
        self.buffer.len() - self.start - D::TERMINATOR
    }

    /// Ends a value whose last part follows `written` units and has `byte_len` bytes.
    fn complete(&mut self, source: Source<'_>, written: usize, byte_len: SQLLEN) -> Result<()> {
        let length = written.saturating_add(self.units(source, byte_len)?);
        if !D::FILLS_UP && length > self.buffer.len() - self.start {
            return Err(self.invalid_length(source, byte_len));
        }
        self.resize(length)
    }

    /// Makes room for a value of `len` units. The driver decides about the size, which can be anything.
    fn resize(&mut self, len: usize) -> Result<()> {
        let len = self.start.saturating_add(len);
        if len <= self.buffer.len() {
            self.buffer.truncate(len);
            return Ok(());
        }
        self.buffer
            .try_reserve_exact(len - self.buffer.len())
            .map_err(|error| {
                Error::invalid_input(format!("Cannot fetch a value of {len} characters or bytes: {error}"))
            })?;
        self.buffer.resize(len, D::Unit::default());
        Ok(())
    }

    /// The units in `byte_len` bytes. Some drivers report odd sizes for text.
    fn units(&self, source: Source<'_>, byte_len: SQLLEN) -> Result<usize> {
        usize::try_from(byte_len)
            .map(|byte_len| byte_len / Self::UNIT)
            .map_err(|_| self.invalid_length(source, byte_len))
    }

    fn call_error(&self, source: Source<'_>, part: &str, ret: SQLRETURN) -> Error {
        let what = format!(
            "'SQLGetData'{part} for {} failed, column index: {}, query: '{}'",
            D::TYPE_NAME,
            self.index,
            source.query
        );
        source.statement.error(what, ret)
    }

    /// The error for a length that a driver cannot mean.
    fn invalid_length(&self, source: Source<'_>, byte_len: SQLLEN) -> Error {
        Error::invalid_input(format!(
            "'SQLGetData' for {} returned invalid length: {byte_len}, column index: {}, query: '{}'",
            D::TYPE_NAME,
            self.index,
            source.query
        ))
    }
}

/// Where values that are stored one after another end, or `None` for NULL.
#[derive(Default)]
struct Ends(Vec<Option<usize>>);

impl Ends {
    fn ranges(&self) -> impl Iterator<Item = Option<Range<usize>>> {
        self.0
            .iter()
            .scan(0, |start, end| Some(end.map(|end| std::mem::replace(start, end)..end)))
    }

    fn write<'v, T: WritableNativeElement>(
        &self,
        vector: Vector<'_, Unknown>,
        value: impl Fn(Range<usize>) -> &'v T::Write,
    ) -> Result<()>
    where
        T::Write: 'v,
    {
        let mut vector = vector.cast::<T>()?;
        vector.set_size(self.0.len())?;
        let mut writer = vector.writer()?;

        for (row, range) in self.ranges().enumerate() {
            writer.set_option(row, range.map(&value))?;
        }
        Ok(())
    }
}

/// Fetches text of any length.
pub struct TextFetcher {
    /// Reads one value at a time. Its buffer is kept between rows for the allocation.
    reader: LongReader<Text>,
    text: String,
    ends: Ends,
}

impl TextFetcher {
    pub fn new(index: SQLUSMALLINT) -> Self {
        Self {
            reader: LongReader::new(index),
            text: String::new(),
            ends: Ends::default(),
        }
    }
}

impl ColumnFetcher for TextFetcher {
    fn reset(&mut self) {
        self.text = String::new();
        self.ends = Ends::default();
    }

    fn fetch(&mut self, source: Source<'_>) -> Result<()> {
        self.reader.buffer.clear();
        let end = self.reader.read(source)?.then(|| {
            let characters = char::decode_utf16(self.reader.buffer.iter().copied());
            // Unpaired surrogates become U+FFFD.
            self.text
                .extend(characters.map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER)));
            self.text.len()
        });
        self.ends.0.push(end);
        Ok(())
    }

    fn write(&mut self, vector: Vector<'_, Unknown>) -> Result<()> {
        self.ends.write::<String>(vector, |range| &self.text[range])?;
        self.reset();
        Ok(())
    }
}

/// Fetches binary data of any length.
pub struct BlobFetcher {
    /// Its buffer has the values of all rows.
    reader: LongReader<Binary>,
    ends: Ends,
}

impl BlobFetcher {
    pub fn new(index: SQLUSMALLINT) -> Self {
        Self {
            reader: LongReader::new(index),
            ends: Ends::default(),
        }
    }
}

impl ColumnFetcher for BlobFetcher {
    fn reset(&mut self) {
        *self = Self::new(self.reader.index);
    }

    fn fetch(&mut self, source: Source<'_>) -> Result<()> {
        let end = self.reader.read(source)?.then_some(self.reader.buffer.len());
        self.ends.0.push(end);
        Ok(())
    }

    fn write(&mut self, vector: Vector<'_, Unknown>) -> Result<()> {
        self.ends
            .write::<BlobValue>(vector, |range| &self.reader.buffer[range])?;
        self.reset();
        Ok(())
    }
}
