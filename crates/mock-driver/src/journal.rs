//! The calls that a connection received, for tests to look at.

use std::sync::Mutex;

use crate::handle::lock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub call: &'static str,
    pub detail: String,
    pub parameters: Option<String>,
}

#[derive(Debug, Default)]
pub struct Journal(Mutex<Vec<Entry>>);

impl Journal {
    pub fn record(&self, call: &'static str, detail: impl Into<String>) {
        self.push(Entry {
            call,
            detail: detail.into(),
            parameters: None,
        });
    }

    pub fn push(&self, entry: Entry) {
        lock(&self.0).push(entry);
    }

    pub fn entries(&self) -> Vec<Entry> {
        lock(&self.0).clone()
    }

    pub fn clear(&self) {
        lock(&self.0).clear();
    }
}
