use std::{iter, ptr::null_mut};

use duckdb_neo::Result;
use odbc_defs::*;

use super::{DriverManager, Environment};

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
            let (ret, texts) = self.read_entry(list, direction, [Text::measure(), Text::measure()]);
            if ret == SQL_NO_DATA {
                break;
            }

            let [Ok(first_length), Ok(second_length)] = texts.map(|text| usize::try_from(text.length)) else {
                return Err(self.error(format!("'{}' length failed", list.function()), ret));
            };
            lengths.push([first_length, second_length]);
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
            let (ret, texts) = self.read_entry(list, direction, lengths.map(Text::with_length));
            if ret == SQL_NO_DATA {
                return Ok(None);
            }
            if !SQL_SUCCEEDED(ret) {
                return Err(self.error(format!("'{}' failed", list.function()), ret));
            }

            let [Some(first_text), Some(second_text)] = texts.map(|text| text.complete()) else {
                return Ok(None);
            };
            entries.push((first_text, second_text));
        }
        Ok(Some(entries))
    }

    fn read_entry(&self, list: List, direction: SQLUSMALLINT, texts: [Text; 2]) -> (SQLRETURN, [Text; 2]) {
        let manager = self.manager();
        let read = match list {
            List::DataSources => DriverManager::SQLDataSourcesW,
            List::Drivers => DriverManager::SQLDriversW,
        };
        let [mut first, mut second] = texts;
        // SAFETY: the environment is live, and the buffers have the capacities passed along.
        let ret = unsafe {
            read(
                manager,
                self.raw(),
                direction,
                first.as_mut_ptr(),
                first.units.len() as SQLSMALLINT,
                &mut first.length,
                second.as_mut_ptr(),
                second.units.len() as SQLSMALLINT,
                &mut second.length,
            )
        };
        (ret, [first, second])
    }
}
