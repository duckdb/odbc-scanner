use std::sync::{Mutex, MutexGuard, PoisonError};

/// Locks also after a panic, which duckdb-neo turns into an error of the call it happened in.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
