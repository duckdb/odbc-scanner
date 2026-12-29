//! Who uses which open connection.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Deref,
    sync::{
        Arc, Condvar, LazyLock, Mutex, PoisonError, Weak,
        atomic::{AtomicI64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use duckdb_neo::{Error, Result};

use super::{Connection, ConnectionStatement};
use crate::{
    odbc::{Statement, StatementHandle},
    sync::lock,
};

/// The open connections nobody uses at the moment.
#[derive(Default)]
struct Registry {
    idle: BTreeMap<i64, Connection>,
    /// The connections that are only taken to free a statement. Whoever wants one waits.
    cleaning: BTreeSet<i64>,
}

/// It is never dropped, so connections stay open when the process ends: some drivers crash when they are called that late.
static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    idle: BTreeMap::new(),
    cleaning: BTreeSet::new(),
});
static CLEANED: Condvar = Condvar::new();

/// Ids are never used again, so that an old one cannot reach another connection. They start at the time to make it
/// unlikely that a number made up by a user is one.
fn next_id() -> i64 {
    static NEXT: LazyLock<AtomicI64> = LazyLock::new(|| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        AtomicI64::new(now.as_micros() as i64)
    });
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The running statement of each connection, by connection id.
static RUNNING: Mutex<BTreeMap<i64, Weak<StatementHandle>>> = Mutex::new(BTreeMap::new());

/// Exclusive use of an open connection. Dropping the lease makes the connection available again.
pub struct Lease {
    id: i64,
    connection: Option<Connection>,
}

impl Lease {
    pub fn new(connection: Connection) -> Self {
        Self {
            id: next_id(),
            connection: Some(connection),
        }
    }

    /// Takes the connection `id`, unless it is closed or in use.
    pub fn take(id: i64) -> Option<Self> {
        let mut registry = lock(&REGISTRY);
        while registry.cleaning.contains(&id) {
            registry = CLEANED.wait(registry).unwrap_or_else(PoisonError::into_inner);
        }

        let connection = registry.idle.remove(&id)?;
        Some(Self {
            id,
            connection: Some(connection),
        })
    }

    /// Like [`Self::take`], for a function whose error tells that the connection was not found `during` a phase.
    pub(super) fn take_for(function: &str, during: &str, id: i64) -> Result<Self> {
        Self::take(id).ok_or_else(|| {
            Error::invalid_input(format!(
                "'{function}' error: ODBC connection not found on {during}, id: {id}"
            ))
        })
    }

    /// Frees the abandoned statements of the connection `id`. If it is in use, its user does that.
    pub(super) fn clean_up(id: i64) {
        let mut registry = lock(&REGISTRY);
        let Some(connection) = registry.idle.remove(&id) else {
            return;
        };
        registry.cleaning.insert(id);
        drop(registry);
        drop(Self {
            id,
            connection: Some(connection),
        });
    }

    pub fn id(&self) -> i64 {
        self.id
    }

    pub fn connection(&self) -> &Connection {
        self.connection
            .as_ref()
            .expect("the lease holds its connection until it ends")
    }

    pub fn statement(&self) -> Result<ConnectionStatement> {
        self.connection().statement(self.id)
    }

    pub fn close(mut self) {
        self.connection = None;
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some(connection) = self.connection.take() else {
            return;
        };
        loop {
            // The registry is not locked during the driver calls, so more statements can be abandoned meanwhile.
            connection.free_abandoned();
            let mut registry = lock(&REGISTRY);
            if !connection.has_abandoned() {
                registry.idle.insert(self.id, connection);
                if registry.cleaning.remove(&self.id) {
                    CLEANED.notify_all();
                }
                return;
            }
        }
    }
}

/// The lease of a running table function. It closes the connection at the end if the call asks for that.
pub struct ScanLease {
    lease: Lease,
    close_connection: bool,
}

impl ScanLease {
    pub fn take(function: &str, id: i64, close_connection: bool) -> Result<Self> {
        Ok(Self {
            lease: Lease::take_for(function, "global init", id)?,
            close_connection,
        })
    }

    pub fn closes_connection(&self) -> bool {
        self.close_connection
    }
}

impl Deref for ScanLease {
    type Target = Lease;

    fn deref(&self) -> &Lease {
        &self.lease
    }
}

impl Drop for ScanLease {
    fn drop(&mut self) {
        if self.close_connection {
            self.lease.connection = None;
        }
    }
}

/// Lets `odbc_cancel_query` find the statement that runs on a connection, until it is dropped.
pub struct Cancellable {
    connection_id: i64,
}

impl Cancellable {
    pub fn new(connection_id: i64, statement: &Statement) -> Self {
        lock(&RUNNING).insert(connection_id, Arc::downgrade(statement.handle()));
        Self { connection_id }
    }
}

impl Drop for Cancellable {
    fn drop(&mut self) {
        lock(&RUNNING).remove(&self.connection_id);
    }
}

/// Cancels what runs on a connection. Returns `false` when nothing does or the driver refuses.
pub fn cancel_running(connection_id: i64) -> bool {
    // The registry must not stay locked during the driver call.
    let statement = lock(&RUNNING).get(&connection_id).and_then(Weak::upgrade);
    statement.is_some_and(|statement| statement.cancel())
}
