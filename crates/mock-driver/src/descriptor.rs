//! The four implicit descriptors of a statement.

use std::sync::{Mutex, atomic::AtomicU32};

use odbc_defs::*;

use crate::{
    handle::{OdbcHandle, Outcome},
    script::Diagnostic,
    statement::Statement,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    AppRow,
    AppParameter,
    Row,
    Parameter,
}

#[repr(C)]
pub struct Descriptor {
    tag: AtomicU32,
    diagnostics: Mutex<Vec<Diagnostic>>,
    role: Role,
    statement: *const Statement,
}

// SAFETY: the tag is the first field of a `repr(C)` struct.
unsafe impl OdbcHandle for Descriptor {
    const TAG: u32 = 0x4d4f_4b04;

    fn tag(&self) -> &AtomicU32 {
        &self.tag
    }

    fn diagnostics(&self) -> &Mutex<Vec<Diagnostic>> {
        &self.diagnostics
    }
}

impl Descriptor {
    pub fn new(role: Role) -> Self {
        Self {
            tag: AtomicU32::new(Self::TAG),
            diagnostics: Mutex::default(),
            role,
            statement: std::ptr::null(),
        }
    }

    pub const fn attach(&mut self, statement: *const Statement) {
        self.statement = statement;
    }

    pub const fn role(&self) -> Role {
        self.role
    }

    pub fn set_field(
        &self,
        record: SQLUSMALLINT,
        field: SQLSMALLINT,
        value: SQLSMALLINT,
    ) -> Outcome {
        if self.role != Role::AppRow {
            return Err(Diagnostic::new(
                "HYC00",
                "[Mock] Only the application row descriptor can be changed",
            )
            .into());
        }
        // SAFETY: the statement owns the descriptor and does not move.
        match unsafe { self.statement.as_ref() } {
            Some(statement) => statement.set_row_descriptor_field(record, field, value),
            None => Err(Diagnostic::new("HY000", "[Mock] The descriptor has no statement").into()),
        }
    }
}
