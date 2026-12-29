use std::{iter, ptr::null_mut};

use duckdb_neo::Result;
use odbc_defs::*;

use super::Environment;

/// How often [`Environment::list`] reads a list that keeps changing.
pub const LISTING_ATTEMPTS: usize = 4;

/// A list of the driver manager. Each entry has two texts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum List {
    /// The names and descriptions of data sources.
    DataSources,
    /// The descriptions and attributes of drivers.
    Drivers,
}

impl List {
    fn function(self) -> &'static str {
        match self {
            Self::DataSources => "SQLDataSourcesW",
            Self::Drivers => "SQLDriversW",
        }
    }
}

/// The buffer for a text and the length the driver manager reports for it.
struct Text {
    units: Vec<SQLWCHAR>,
    length: SQLSMALLINT,
}

impl Text {
    /// Only asks for the length.
    fn measure() -> Self {
        Self {
            units: Vec::new(),
            length: -1,
        }
    }

    fn with_length(length: usize) -> Self {
        Self {
            units: vec![0; length + 1],
            length: 0,
        }
    }

    fn as_mut_ptr(&mut self) -> *mut SQLWCHAR {
        if self.units.is_empty() {
            null_mut()
        } else {
            self.units.as_mut_ptr()
        }
    }

    /// The text, if it has the length the buffer was made for.
    fn complete(&self) -> Option<String> {
        let length = self.units.len() - 1;
        (self.length as usize == length).then(|| String::from_utf16_lossy(&self.units[..length]))
    }
}

/// The directions that visit a list from `first` on.
fn directions(first: SQLUSMALLINT) -> impl Iterator<Item = SQLUSMALLINT> {
    iter::once(first).chain(iter::repeat(SQL_FETCH_NEXT as SQLUSMALLINT))
}

impl Environment {
    /// Reads a list from `first` on. Returns `None` when it changed during every attempt, between reading the lengths
    /// and the texts.
    pub fn list(&self, list: List, first: SQLUSMALLINT) -> Result<Option<Vec<(String, String)>>> {
        for _ in 0..LISTING_ATTEMPTS {
            let lengths = self.list_lengths(list, first)?;
            if let Some(entries) = self.list_texts(list, first, &lengths)? {
                return Ok(Some(entries));
            }
        }
        Ok(None)
    }

    fn list_lengths(&self, list: List, first: SQLUSMALLINT) -> Result<Vec<[usize; 2]>> {
        let mut lengths = Vec::new();
        for direction in directions(first) {
            let mut texts = [Text::measure(), Text::measure()];
            let ret = self.read_entry(list, direction, &mut texts);
            if ret == SQL_NO_DATA {
                break;
            }

            let [Ok(first), Ok(second)] = texts.map(|text| usize::try_from(text.length)) else {
                return Err(self.error(format!("'{}' length failed", list.function()), ret));
            };
            lengths.push([first, second]);
        }
        Ok(lengths)
    }

    /// Reads as many entries as there are lengths. Returns `None` when they do not match.
    fn list_texts(
        &self,
        list: List,
        first: SQLUSMALLINT,
        lengths: &[[usize; 2]],
    ) -> Result<Option<Vec<(String, String)>>> {
        let mut entries = Vec::with_capacity(lengths.len());
        for (direction, lengths) in directions(first).zip(lengths) {
            let mut texts = lengths.map(Text::with_length);
            let ret = self.read_entry(list, direction, &mut texts);
            if ret == SQL_NO_DATA {
                return Ok(None);
            }
            if !SQL_SUCCEEDED(ret) {
                return Err(self.error(format!("'{}' failed", list.function()), ret));
            }

            let [Some(first), Some(second)] = texts.map(|text| text.complete()) else {
                return Ok(None);
            };
            entries.push((first, second));
        }
        Ok(Some(entries))
    }

    fn read_entry(&self, list: List, direction: SQLUSMALLINT, [first, second]: &mut [Text; 2]) -> SQLRETURN {
        let manager = self.manager();
        let (first_text, second_text) = (first.as_mut_ptr(), second.as_mut_ptr());
        let (first_capacity, second_capacity) = (first.units.len() as SQLSMALLINT, second.units.len() as SQLSMALLINT);
        // SAFETY: the environment is live, and the buffers have the capacities passed along.
        unsafe {
            match list {
                List::DataSources => manager.SQLDataSourcesW(
                    self.raw(),
                    direction,
                    first_text,
                    first_capacity,
                    &mut first.length,
                    second_text,
                    second_capacity,
                    &mut second.length,
                ),
                List::Drivers => manager.SQLDriversW(
                    self.raw(),
                    direction,
                    first_text,
                    first_capacity,
                    &mut first.length,
                    second_text,
                    second_capacity,
                    &mut second.length,
                ),
            }
        }
    }
}
