//! The four implicit descriptors of a statement.

use odbc_defs::*;

use crate::{
    handle::{Header, OdbcHandle, Outcome},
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
    header: Header,
    role: Role,
    statement: *const Statement,
}

// SAFETY: the header is the first field of a `repr(C)` struct.
unsafe impl OdbcHandle for Descriptor {
    const TAG: u32 = 0x4d4f_4b04;

    fn header(&self) -> &Header {
        &self.header
    }
}

impl Descriptor {
    pub fn new(role: Role) -> Self {
        Self {
            header: Header::new::<Self>(),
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

    pub fn set_field(&self, record: SQLUSMALLINT, field: SQLSMALLINT, value: SQLSMALLINT) -> Outcome {
        if self.role != Role::AppRow {
            return Err(Diagnostic::new("HYC00", "[Mock] Only the application row descriptor can be changed").into());
        }
        // SAFETY: the statement owns the descriptor and does not move.
        match unsafe { self.statement.as_ref() } {
            Some(statement) => statement.set_row_descriptor_field(record, field, value),
            None => Err(Diagnostic::new("HY000", "[Mock] The descriptor has no statement").into()),
        }
    }
}
