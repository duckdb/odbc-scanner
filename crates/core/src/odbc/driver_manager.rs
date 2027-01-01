//! The ODBC driver manager: unixODBC on Linux and macOS, `odbc32.dll` on Windows.
//!
//! The extension does not link it, so that it also loads where no driver manager is installed. The library is opened on
//! first use and never closed.
//!
//! Drivers written in C++ can let exceptions escape, against the rules of ODBC. The functions are declared as unwinding to
//! give that a defined end: Rust cannot catch such an exception, so the process aborts.

use std::{ffi::c_void, sync::LazyLock};

use duckdb_neo::{Error, Result};
use odbc_defs::*;

#[cfg(windows)]
const LIBRARY_NAMES: &[&str] = &["odbc32.dll"];
// dlopen does not search the prefixes of Homebrew (Apple silicon, Intel) and MacPorts.
#[cfg(target_os = "macos")]
const LIBRARY_NAMES: &[&str] = &[
    "libodbc.2.dylib",
    "/opt/homebrew/opt/unixodbc/lib/libodbc.2.dylib",
    "/usr/local/opt/unixodbc/lib/libodbc.2.dylib",
    "/opt/local/lib/libodbc.2.dylib",
];
#[cfg(not(any(windows, target_os = "macos")))]
const LIBRARY_NAMES: &[&str] = &["libodbc.so.2", "libodbc.so"];

#[cfg(windows)]
const INSTALL_HINT: &str = "please check that ODBC Driver Manager is available in the system";
#[cfg(target_os = "macos")]
const INSTALL_HINT: &str = "please install unixODBC, for example: 'brew install unixodbc'";
#[cfg(not(any(windows, target_os = "macos")))]
const INSTALL_HINT: &str = "please install unixODBC, for example: 'apt install unixodbc' or 'dnf install unixODBC'";

macro_rules! driver_manager {
    ($(fn $name:ident($($arg:ident: $type:ty),* $(,)?);)+) => {
        /// The functions of the driver manager the extension calls.
        #[allow(non_snake_case)]
        pub struct DriverManager {
            $($name: unsafe extern "system-unwind" fn($($type),*) -> SQLRETURN,)+
        }

        #[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
        impl DriverManager {
            fn resolve(library: &Library) -> std::result::Result<Self, String> {
                Ok(Self {
                    $($name: {
                        let symbol = library.symbol(concat!(stringify!($name), "\0"))?;
                        // SAFETY: the ODBC specification fixes the signature of the function of this name.
                        unsafe {
                            std::mem::transmute::<*mut c_void, unsafe extern "system-unwind" fn($($type),*) -> SQLRETURN>(symbol)
                        }
                    },)+
                })
            }

            $(pub unsafe fn $name(&self, $($arg: $type),*) -> SQLRETURN {
                // SAFETY: the caller upholds the contract of the ODBC function.
                unsafe { (self.$name)($($arg),*) }
            })+
        }
    };
}

driver_manager! {
    fn SQLAllocHandle(handle_type: SQLSMALLINT, input: SQLHANDLE, output: *mut SQLHANDLE);
    fn SQLBindCol(
        statement: SQLHSTMT, column: SQLUSMALLINT, c_type: SQLSMALLINT, value: SQLPOINTER, length: SQLLEN,
        indicator: *mut SQLLEN,
    );
    fn SQLBindParameter(
        statement: SQLHSTMT, parameter: SQLUSMALLINT, direction: SQLSMALLINT, c_type: SQLSMALLINT,
        sql_type: SQLSMALLINT, column_size: SQLULEN, digits: SQLSMALLINT, value: SQLPOINTER, length: SQLLEN,
        indicator: *mut SQLLEN,
    );
    fn SQLCancelHandle(handle_type: SQLSMALLINT, handle: SQLHANDLE);
    fn SQLColAttributeW(
        statement: SQLHSTMT, column: SQLUSMALLINT, field: SQLUSMALLINT, text: SQLPOINTER, capacity: SQLSMALLINT,
        length: *mut SQLSMALLINT, number: *mut SQLLEN,
    );
    fn SQLDataSourcesW(
        environment: SQLHENV, direction: SQLUSMALLINT, name: *mut SQLWCHAR, name_capacity: SQLSMALLINT,
        name_length: *mut SQLSMALLINT, description: *mut SQLWCHAR, description_capacity: SQLSMALLINT,
        description_length: *mut SQLSMALLINT,
    );
    fn SQLDescribeParam(
        statement: SQLHSTMT, parameter: SQLUSMALLINT, sql_type: *mut SQLSMALLINT, size: *mut SQLULEN,
        digits: *mut SQLSMALLINT, nullable: *mut SQLSMALLINT,
    );
    fn SQLDisconnect(connection: SQLHDBC);
    fn SQLDriverConnectW(
        connection: SQLHDBC, window: SQLHWND, input: *mut SQLWCHAR, input_length: SQLSMALLINT, output: *mut SQLWCHAR,
        output_capacity: SQLSMALLINT, output_length: *mut SQLSMALLINT, completion: SQLUSMALLINT,
    );
    fn SQLDriversW(
        environment: SQLHENV, direction: SQLUSMALLINT, description: *mut SQLWCHAR, description_capacity: SQLSMALLINT,
        description_length: *mut SQLSMALLINT, attributes: *mut SQLWCHAR, attributes_capacity: SQLSMALLINT,
        attributes_length: *mut SQLSMALLINT,
    );
    fn SQLEndTran(handle_type: SQLSMALLINT, handle: SQLHANDLE, completion: SQLSMALLINT);
    fn SQLExecDirectW(statement: SQLHSTMT, text: *mut SQLWCHAR, length: SQLINTEGER);
    fn SQLExecute(statement: SQLHSTMT);
    fn SQLFetch(statement: SQLHSTMT);
    fn SQLFreeHandle(handle_type: SQLSMALLINT, handle: SQLHANDLE);
    fn SQLFreeStmt(statement: SQLHSTMT, option: SQLUSMALLINT);
    fn SQLGetConnectAttr(
        connection: SQLHDBC, attribute: SQLINTEGER, value: SQLPOINTER, capacity: SQLINTEGER, length: *mut SQLINTEGER,
    );
    fn SQLGetData(
        statement: SQLHSTMT, column: SQLUSMALLINT, c_type: SQLSMALLINT, value: SQLPOINTER, capacity: SQLLEN,
        indicator: *mut SQLLEN,
    );
    fn SQLGetDiagRecW(
        handle_type: SQLSMALLINT, handle: SQLHANDLE, record: SQLSMALLINT, state: *mut SQLWCHAR,
        native_error: *mut SQLINTEGER, message: *mut SQLWCHAR, message_capacity: SQLSMALLINT,
        message_length: *mut SQLSMALLINT,
    );
    fn SQLGetInfo(
        connection: SQLHDBC, info: SQLUSMALLINT, value: SQLPOINTER, capacity: SQLSMALLINT, length: *mut SQLSMALLINT,
    );
    fn SQLGetStmtAttr(
        statement: SQLHSTMT, attribute: SQLINTEGER, value: SQLPOINTER, capacity: SQLINTEGER, length: *mut SQLINTEGER,
    );
    fn SQLNumParams(statement: SQLHSTMT, count: *mut SQLSMALLINT);
    fn SQLNumResultCols(statement: SQLHSTMT, count: *mut SQLSMALLINT);
    fn SQLPrepareW(statement: SQLHSTMT, text: *mut SQLWCHAR, length: SQLINTEGER);
    fn SQLRowCount(statement: SQLHSTMT, count: *mut SQLLEN);
    fn SQLSetConnectAttr(connection: SQLHDBC, attribute: SQLINTEGER, value: SQLPOINTER, length: SQLINTEGER);
    fn SQLSetConnectAttrW(connection: SQLHDBC, attribute: SQLINTEGER, value: SQLPOINTER, length: SQLINTEGER);
    fn SQLSetDescField(
        descriptor: SQLHDESC, record: SQLSMALLINT, field: SQLSMALLINT, value: SQLPOINTER, length: SQLINTEGER,
    );
    fn SQLSetEnvAttr(environment: SQLHENV, attribute: SQLINTEGER, value: SQLPOINTER, length: SQLINTEGER);
}

impl DriverManager {
    /// The driver manager, loaded by the first call.
    pub fn get() -> Result<&'static Self> {
        static LOADED: LazyLock<std::result::Result<DriverManager, String>> = LazyLock::new(load);
        LOADED.as_ref().map_err(Error::invalid_input)
    }
}

fn load() -> std::result::Result<DriverManager, String> {
    let mut last_error = String::new();
    for name in LIBRARY_NAMES {
        match Library::open(name) {
            Ok(library) => return DriverManager::resolve(&library),
            Err(error) => last_error = error,
        }
    }

    let attempted: Vec<String> = LIBRARY_NAMES.iter().map(|name| format!("'{name}'")).collect();
    Err(format!(
        "ODBC driver manager library cannot be loaded, {INSTALL_HINT}, attempted: {}, last error: {last_error}",
        attempted.join(", ")
    ))
}

/// An open shared library. It stays loaded: the resolved functions are used until the process ends.
struct Library {
    handle: *mut c_void,
    name: &'static str,
}

impl Library {
    /// Finds `name`, which ends with a NUL.
    fn symbol(&self, name: &'static str) -> std::result::Result<*mut c_void, String> {
        // SAFETY: the handle is an open library, and the name is NUL-terminated.
        let symbol = unsafe { sys::find_symbol(self.handle, name.as_ptr().cast()) };
        if symbol.is_null() {
            return Err(format!(
                "ODBC driver manager library loaded from: '{}' does not provide function: '{}'",
                self.name,
                name.trim_end_matches('\0')
            ));
        }
        Ok(symbol)
    }
}

#[cfg(unix)]
impl Library {
    fn open(name: &'static str) -> std::result::Result<Self, String> {
        let path = std::ffi::CString::new(name).map_err(|error| error.to_string())?;
        // SAFETY: the path is NUL-terminated, and loading the driver manager has no other preconditions.
        let handle = unsafe { sys::dlopen(path.as_ptr(), sys::RTLD_NOW | sys::RTLD_LOCAL) };
        if handle.is_null() {
            // SAFETY: dlerror returns null or a string that is valid until the next dl call of this thread.
            let message = unsafe {
                let message = sys::dlerror();
                (!message.is_null()).then(|| std::ffi::CStr::from_ptr(message).to_string_lossy().into_owned())
            };
            return Err(message.unwrap_or_else(|| "N/A".to_owned()));
        }
        Ok(Self { handle, name })
    }
}

#[cfg(windows)]
impl Library {
    fn open(name: &'static str) -> std::result::Result<Self, String> {
        let path: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: the path is NUL-terminated, and only the system directory is searched.
        let handle =
            unsafe { sys::LoadLibraryExW(path.as_ptr(), std::ptr::null_mut(), sys::LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if handle.is_null() {
            let code = std::io::Error::last_os_error().raw_os_error().unwrap_or_default();
            return Err(format!("error code: {code}"));
        }
        Ok(Self { handle, name })
    }
}

#[cfg(unix)]
mod sys {
    use std::ffi::{c_char, c_int, c_void};

    pub const RTLD_NOW: c_int = 2;
    #[cfg(target_os = "macos")]
    pub const RTLD_LOCAL: c_int = 4;
    #[cfg(not(target_os = "macos"))]
    pub const RTLD_LOCAL: c_int = 0;

    unsafe extern "C" {
        pub fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
        pub fn dlerror() -> *const c_char;
        #[link_name = "dlsym"]
        pub fn find_symbol(library: *mut c_void, name: *const c_char) -> *mut c_void;
    }
}

#[cfg(windows)]
mod sys {
    use std::ffi::{c_char, c_void};

    pub const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn LoadLibraryExW(path: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        #[link_name = "GetProcAddress"]
        pub fn find_symbol(library: *mut c_void, name: *const c_char) -> *mut c_void;
    }
}
