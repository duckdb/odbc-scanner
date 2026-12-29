//! What environments, connections, statements and descriptors have in common.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
};

use odbc_defs::*;

use crate::script::Diagnostic;

/// The diagnostics of a call that returns `SQL_ERROR`.
#[derive(Debug, PartialEq, Eq)]
pub struct Failure(pub Vec<Diagnostic>);

impl From<Diagnostic> for Failure {
    fn from(diagnostic: Diagnostic) -> Self {
        Self(vec![diagnostic])
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Completion {
    /// With warnings the call returns `SQL_SUCCESS_WITH_INFO`.
    Success(Vec<Diagnostic>),
    NoData,
}

impl Completion {
    pub const fn success() -> Self {
        Self::Success(Vec::new())
    }
}

pub type Outcome = Result<Completion, Failure>;

/// Locks also after a panic, which the entry points turn into an error.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What every object behind an ODBC handle starts with.
#[repr(C)]
pub struct Header {
    /// Tells the type of the object, 0 once it is freed. First, since it is read before the type is known.
    tag: AtomicU32,
    diagnostics: Mutex<Vec<Diagnostic>>,
}

impl Header {
    pub fn new<T: OdbcHandle>() -> Self {
        Self {
            tag: AtomicU32::new(T::TAG),
            diagnostics: Mutex::default(),
        }
    }

    /// Makes the handle invalid.
    pub fn retire(&self) {
        self.tag.store(0, Ordering::Relaxed);
    }

    /// The record of the last call, counted from 0.
    pub fn diagnostic(&self, index: usize) -> Option<Diagnostic> {
        lock(&self.diagnostics).get(index).cloned()
    }
}

/// An object behind an ODBC handle.
///
/// # Safety
///
/// The type must be `repr(C)` with the `Header` that `header` returns as its first field.
pub unsafe trait OdbcHandle {
    const TAG: u32;

    fn header(&self) -> &Header;

    /// Finds the object, `None` for a handle of another type.
    ///
    /// # Safety
    ///
    /// The handle must be null or point to a live object of this driver, which outlives the reference.
    unsafe fn from_handle<'a>(handle: SQLHANDLE) -> Option<&'a Self>
    where
        Self: Sized,
    {
        // SAFETY: every handle of this driver points to a struct that starts with its tag.
        let tag = unsafe { handle.cast::<AtomicU32>().as_ref() }?;
        if tag.load(Ordering::Relaxed) != Self::TAG {
            return None;
        }
        // SAFETY: the tag tells that the object has this type.
        unsafe { handle.cast::<Self>().as_ref() }
    }

    /// Keeps the diagnostics for `SQLGetDiagRec` and tells the return code.
    fn finish(&self, outcome: Outcome) -> SQLRETURN {
        let (code, diagnostics) = match outcome {
            Ok(Completion::Success(warnings)) if warnings.is_empty() => (SQL_SUCCESS, warnings),
            Ok(Completion::Success(warnings)) => (SQL_SUCCESS_WITH_INFO, warnings),
            Ok(Completion::NoData) => (SQL_NO_DATA, Vec::new()),
            Err(Failure(diagnostics)) => (SQL_ERROR, diagnostics),
        };
        *lock(&self.header().diagnostics) = diagnostics;
        code
    }
}

/// Keeps a panic from unwinding into the driver manager.
pub fn guard(body: impl FnOnce() -> SQLRETURN) -> SQLRETURN {
    catch_unwind(AssertUnwindSafe(body)).unwrap_or(SQL_ERROR)
}

/// Runs an ODBC function on the object behind a handle.
///
/// # Safety
///
/// As for [`OdbcHandle::from_handle`].
pub unsafe fn with_handle<T: OdbcHandle>(handle: SQLHANDLE, body: impl FnOnce(&T) -> Outcome) -> SQLRETURN {
    guard(|| {
        // SAFETY: the caller guarantees a valid handle.
        let Some(object) = (unsafe { T::from_handle(handle) }) else {
            return SQL_INVALID_HANDLE;
        };
        object.finish(body(object))
    })
}
