use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Deref,
    ptr::null_mut,
    sync::{
        Arc, Condvar, LazyLock, Mutex, PoisonError, Weak,
        atomic::{AtomicI64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use duckdb_neo::{Error, Result, connection::Context, logical_type::LogicalTypeID, value::Value};
use odbc_defs::{vendor::SQL_COPT_SS_ACCESS_TOKEN, *};

use crate::{
    arguments::type_id,
    dbms::Dbms,
    odbc::{Diagnostics, DriverManager, Environment, Statement, StatementHandle, WideText},
    sync::lock,
};

const INFO_CAPACITY: usize = 256;

/// An open connection to a data source.
pub struct Connection {
    handle: ConnectionHandle,
    dbms: Dbms,
    /// All statements that are not freed yet.
    statements: Mutex<Vec<Arc<StatementHandle>>>,
}

/// A statement of an open connection. When it is dropped while others use the connection, its handle is freed as soon
/// as they are done.
pub struct ConnectionStatement {
    statement: Statement,
    connection_id: i64,
}

impl Deref for ConnectionStatement {
    type Target = Statement;

    fn deref(&self) -> &Statement {
        &self.statement
    }
}

impl Drop for ConnectionStatement {
    fn drop(&mut self) {
        self.statement.abandon();
        Lease::clean_up(self.connection_id);
    }
}

/// An attribute to set before connecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionAttribute {
    pub key: SQLINTEGER,
    pub value: i64,
}

/// A connection handle, connected or not, and the environment it lives in.
struct ConnectionHandle {
    environment: Environment,
    raw: SQLHDBC,
}

// SAFETY: ODBC handles are not bound to a thread, and a connection is owned by one user at a time.
unsafe impl Send for ConnectionHandle {}
// SAFETY: through a shared reference only calls are made that ODBC allows on any thread.
unsafe impl Sync for ConnectionHandle {}

impl ConnectionHandle {
    fn new(environment: Environment) -> Result<Self> {
        let mut raw = null_mut();
        // SAFETY: the environment is live, and `raw` receives the new handle.
        let ret = unsafe {
            environment
                .manager()
                .SQLAllocHandle(SQL_HANDLE_DBC, environment.raw(), &mut raw)
        };
        if !SQL_SUCCEEDED(ret) {
            return Err(Error::invalid_input(format!(
                "'SQLAllocHandle' failed for DBC handle, return: {ret}"
            )));
        }
        Ok(Self { environment, raw })
    }

    fn manager(&self) -> &'static DriverManager {
        self.environment.manager()
    }

    fn error(&self, what: impl std::fmt::Display, ret: SQLRETURN) -> Error {
        // SAFETY: the handle is live.
        unsafe { Diagnostics::read(self.manager(), SQL_HANDLE_DBC, self.raw) }.into_error(what, ret)
    }

    /// Passes a token for Microsoft Entra ID to the driver of SQL Server. Returns the buffer that holds it: driver
    /// managers keep the address and hand it to the driver when connecting.
    fn set_access_token(&self, token: &str, masked_url: &str) -> Result<Vec<u8>> {
        // The driver expects its ACCESSTOKEN struct: the size in bytes, followed by the token in UTF-16LE.
        let token = WideText::new(token);
        let mut buffer = (token.byte_len() as u32).to_ne_bytes().to_vec();
        buffer.extend(token.as_units().iter().flat_map(|unit| unit.to_ne_bytes()));

        // SAFETY: the buffer is not changed, and the caller keeps it until the connection is open.
        let ret = unsafe {
            self.manager().SQLSetConnectAttrW(
                self.raw,
                SQL_COPT_SS_ACCESS_TOKEN,
                buffer.as_mut_ptr().cast(),
                SQL_IS_POINTER,
            )
        };
        if !SQL_SUCCEEDED(ret) {
            let what =
                format!("'SQLSetConnectAttrW' failed for SQL_COPT_SS_ACCESS_TOKEN, connection string: '{masked_url}'");
            return Err(self.error(what, ret));
        }
        Ok(buffer)
    }

    fn set_attribute(&self, attribute: ConnectionAttribute, masked_url: &str) -> Result<()> {
        let ConnectionAttribute { key, value } = attribute;
        // SAFETY: integer attributes are passed in place of a pointer.
        let ret = unsafe {
            self.manager()
                .SQLSetConnectAttr(self.raw, key, value as isize as SQLPOINTER, 0)
        };
        if !SQL_SUCCEEDED(ret) {
            let what = format!(
                "'SQLSetConnectAttr' failed, attribute key: {key} value: {value}, connection string: '{masked_url}'"
            );
            return Err(self.error(what, ret));
        }
        Ok(())
    }

    fn connect(&self, url: &str, masked_url: &str) -> Result<()> {
        let mut url = WideText::new(url);
        let length = url.len() as SQLSMALLINT;
        // SAFETY: the connection string lives for the call, and no output is requested.
        let ret = unsafe {
            self.manager().SQLDriverConnectW(
                self.raw,
                null_mut(),
                url.as_mut_ptr(),
                length,
                null_mut(),
                0,
                null_mut(),
                SQL_DRIVER_NOPROMPT,
            )
        };
        if !SQL_SUCCEEDED(ret) {
            let what = format!("'SQLDriverConnect' failed, connection string: '{masked_url}'");
            return Err(self.error(what, ret));
        }
        Ok(())
    }

    fn info(&self, info: SQLUSMALLINT, info_name: &str, masked_url: &str) -> Result<String> {
        let mut text = [0u8; INFO_CAPACITY];
        let mut length = 0;
        // SAFETY: the buffer has the capacity passed along.
        let ret = unsafe {
            self.manager().SQLGetInfo(
                self.raw,
                info,
                text.as_mut_ptr().cast(),
                INFO_CAPACITY as SQLSMALLINT,
                &mut length,
            )
        };
        if !SQL_SUCCEEDED(ret) {
            let what = format!("'SQLGetInfo' failed for {info_name}, connection string: '{masked_url}'");
            return Err(self.error(what, ret));
        }
        let length = usize::try_from(length).unwrap_or(0).min(INFO_CAPACITY - 1);
        Ok(String::from_utf8_lossy(&text[..length]).into_owned())
    }
}

impl Drop for ConnectionHandle {
    fn drop(&mut self) {
        // SAFETY: the handle is live, and its statements were freed before. Disconnecting a handle that is not
        // connected fails without an effect.
        unsafe {
            self.manager().SQLDisconnect(self.raw);
            self.manager().SQLFreeHandle(SQL_HANDLE_DBC, self.raw);
        }
    }
}

impl Connection {
    /// Connects with an ODBC connection string. An empty access token is not used.
    pub fn open(url: &str, access_token: &str, attributes: &[ConnectionAttribute]) -> Result<Self> {
        let handle = ConnectionHandle::new(Environment::new()?)?;
        let masked_url = mask_credentials(url);

        let token_buffer = (!access_token.is_empty())
            .then(|| handle.set_access_token(access_token, &masked_url))
            .transpose()?;
        for attribute in attributes {
            handle.set_attribute(*attribute, &masked_url)?;
        }
        handle.connect(url, &masked_url)?;
        drop(token_buffer);

        let dbms_name = handle.info(SQL_DBMS_NAME, "SQL_DBMS_NAME", &masked_url)?;
        let driver_name = handle.info(SQL_DRIVER_NAME, "SQL_DRIVER_NAME", &masked_url)?;
        Ok(Self {
            handle,
            dbms: Dbms::from_names(&dbms_name, &driver_name),
            statements: Mutex::default(),
        })
    }

    pub fn dbms(&self) -> Dbms {
        self.dbms
    }

    fn has_abandoned(&self) -> bool {
        lock(&self.statements).iter().any(|statement| statement.is_abandoned())
    }

    /// Frees the statements that were dropped.
    fn free_abandoned(&self) {
        lock(&self.statements).retain(|statement| {
            let keep = !statement.is_abandoned();
            if !keep {
                statement.free();
            }
            keep
        });
    }

    pub fn autocommit(&self) -> Result<SQLUINTEGER> {
        let mut mode: SQLUINTEGER = 0;
        // SAFETY: the attribute is a 32-bit integer.
        let ret = unsafe {
            self.handle.manager().SQLGetConnectAttr(
                self.handle.raw,
                SQL_ATTR_AUTOCOMMIT,
                (&raw mut mode).cast(),
                size_of_val(&mode) as SQLINTEGER,
                null_mut(),
            )
        };
        if !SQL_SUCCEEDED(ret) {
            return Err(self
                .handle
                .error("'SQLGetConnectAttr' failed for SQL_ATTR_AUTOCOMMIT", ret));
        }
        Ok(mode)
    }

    /// Sets the autocommit mode. `value_name` names the attribute or value in the error.
    pub fn set_autocommit(&self, mode: SQLUINTEGER, value_name: &str) -> Result<()> {
        // SAFETY: integer attributes are passed in place of a pointer.
        let ret = unsafe {
            self.handle.manager().SQLSetConnectAttr(
                self.handle.raw,
                SQL_ATTR_AUTOCOMMIT,
                mode as usize as SQLPOINTER,
                0,
            )
        };
        if !SQL_SUCCEEDED(ret) {
            return Err(self
                .handle
                .error(format!("'SQLSetConnectAttr' failed for {value_name}"), ret));
        }
        Ok(())
    }

    pub fn end_transaction(&self, end: TransactionEnd) -> Result<()> {
        let (completion, name) = match end {
            TransactionEnd::Commit => (SQL_COMMIT, "SQL_COMMIT"),
            TransactionEnd::Rollback => (SQL_ROLLBACK, "SQL_ROLLBACK"),
        };
        // SAFETY: the handle is live.
        let ret = unsafe {
            self.handle
                .manager()
                .SQLEndTran(SQL_HANDLE_DBC, self.handle.raw, completion)
        };
        if !SQL_SUCCEEDED(ret) {
            return Err(self.handle.error(format!("'SQLEndTran' failed for {name}"), ret));
        }
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        for statement in lock(&self.statements).drain(..) {
            statement.free();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionEnd {
    Commit,
    Rollback,
}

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
    fn take_for(function: &str, during: &str, id: i64) -> Result<Self> {
        Self::take(id).ok_or_else(|| {
            Error::invalid_input(format!(
                "'{function}' error: ODBC connection not found on {during}, id: {id}"
            ))
        })
    }

    /// Frees the abandoned statements of the connection `id`. If it is in use, its user does that.
    fn clean_up(id: i64) {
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
        let connection = self.connection();
        // SAFETY: the handle is connected, and dropping the connection frees its statements first.
        let statement = unsafe { Statement::allocate(connection.handle.manager(), connection.handle.raw)? };
        lock(&connection.statements).push(Arc::clone(statement.handle()));
        Ok(ConnectionStatement {
            statement,
            connection_id: self.id,
        })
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

/// The connection that the first argument of a table function names.
pub struct ConnectionArgument {
    pub lease: Lease,
    /// The connection was opened from a connection string, for this call only.
    pub one_off: bool,
}

impl ConnectionArgument {
    pub fn resolve(function: &str, argument: &Value) -> Result<Self> {
        if argument.is_null()? {
            return Err(Error::invalid_input(format!(
                "'{function}' error: specified ODBC connection must be not NULL"
            )));
        }
        match type_id(&argument.logical_type()?)? {
            LogicalTypeID::Varchar => {
                let url: String = argument.get()?.unwrap_or_default();
                Ok(Self {
                    lease: Lease::new(Connection::open(&url, "", &[])?),
                    one_off: true,
                })
            }
            LogicalTypeID::BigInt => {
                let id = argument.get()?.unwrap_or_default();
                let lease = Lease::take_for(function, "bind", id)?;
                Ok(Self { lease, one_off: false })
            }
            id => Err(Error::invalid_input(format!(
                "'{function}' error: invalid first argument specified, type ID: {}, must be either 'BIGINT' as an \
                 output of 'odbc_connect()' (example: 'FROM odbc_query(getvariable('conn'), ...)') or an ODBC \
                 connection string (for one-off queries)",
                id as u32
            ))),
        }
    }

    /// Whether to close the connection after the call, given the caller's `close_connection`.
    pub fn close_after(&self, function: &str, requested: Option<bool>) -> Result<bool> {
        match requested {
            Some(false) if self.one_off => Err(Error::invalid_input(format!(
                "'{function}' error: 'close_connection=FALSE' option cannot be specified along with a connection string"
            ))),
            Some(close) => Ok(close),
            None => Ok(self.one_off),
        }
    }
}

/// Fails when `enable_external_access` is off: drivers reach files and hosts past DuckDB's file systems.
pub fn verify_external_access(context: &Context) -> Result<()> {
    let setting = context.config()?.try_get_value("enable_external_access")?;
    match setting.map(|(value, _)| value.get::<bool>()).transpose()?.flatten() {
        Some(false) => Err(Error::invalid_input(
            "ODBC connections cannot be opened when external access is disabled (enable_external_access)",
        )),
        _ => Ok(()),
    }
}

/// Hides the user name and the password of a connection string.
fn mask_credentials(url: &str) -> String {
    mask_value(&mask_value(url, "UID="), "PWD=")
}

/// Masks what follows each `key`. A value in braces can contain anything, so everything up to the end of the line goes.
fn mask_value(url: &str, key: &str) -> String {
    let mut masked = String::with_capacity(url.len());
    let mut rest = url;
    while let Some(start) = find_ignore_ascii_case(rest, key) {
        let value = &rest[start + key.len()..];
        let length = if value.starts_with('{') {
            value.find(['\n', '\r']).unwrap_or(value.len())
        } else {
            value.find(';').unwrap_or(value.len())
        };
        if length == 0 {
            masked.push_str(&rest[..start + key.len()]);
        } else {
            masked.push_str(&rest[..start]);
            masked.push_str(key);
            masked.push_str("***");
        }
        rest = &value[length..];
    }
    masked.push_str(rest);
    masked
}

fn find_ignore_ascii_case(text: &str, key: &str) -> Option<usize> {
    text.as_bytes()
        .windows(key.len())
        .position(|window| window.eq_ignore_ascii_case(key.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_credentials() {
        let cases = [
            ("Driver=x;uid=foo;Pwd=bar", "Driver=x;UID=***;PWD=***"),
            ("UID=foo;PWD=bar;Server=y;", "UID=***;PWD=***;Server=y;"),
            ("PWD={a;b};Server=y", "PWD=***"),
            ("UID={a;PWD=b", "UID=***"),
            ("UID=;PWD=b", "UID=;PWD=***"),
            ("PWD=a;PWD=b", "PWD=***;PWD=***"),
            ("Server=\u{e9};PWD=\u{e9}", "Server=\u{e9};PWD=***"),
            ("Driver=x", "Driver=x"),
            ("", ""),
        ];
        for (url, expected) in cases {
            assert_eq!(mask_credentials(url), expected, "{url}");
        }
    }
}
