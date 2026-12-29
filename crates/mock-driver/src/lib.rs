//! An ODBC driver for tests that imitates the behaviour of other database drivers.
//!
//! The driver manager loads it like any other driver, `Driver=/path/to/libodbc_mock_driver.so` needs no registration.
//! There is no database behind it: the text of a statement says what the statement returns and which calls fail.
//!
//! # Connection string
//!
//! | Keyword | Meaning |
//! |---|---|
//! | `DBMS` | the name `SQLGetInfo(SQL_DBMS_NAME)` returns, `Mock` by default |
//! | `DRIVER_NAME` | the same for `SQL_DRIVER_NAME` |
//! | `DEFINE={…}` | clauses as for `DEFINE CONNECTION AS`, in force before the connection is made |
//!
//! Other keywords are ignored. The known connection attributes are checked and recorded, others are refused. The access
//! token of SQL Server (attribute 1256) is recorded as text, the token `rejected` makes the call fail.
//!
//! # Statements
//!
//! A statement consists of clauses separated by `;`. Keywords are upper case, strings are quoted as in SQL.
//!
//! ```text
//! COLUMNS id INTEGER, name VARCHAR(10); ROW 1, 'one'; ROW 2, NULL
//! COUNT 3
//! BINDINGS ?, ? VARCHAR(10)
//! ```
//!
//! | Clause | Meaning |
//! |---|---|
//! | `COLUMNS column, …` | the columns of the result set |
//! | `ROW value, …` | a row |
//! | `ROWS n value, …` | the same row `n` times |
//! | `EXECUTED column, …` or `EXECUTED NONE` | other columns after execution than after preparation |
//! | `COUNT n` | the row count of a statement without a result set |
//! | `NO DATA` | `SQLExecute` returns `SQL_NO_DATA` |
//! | `PARAMS marker, …` | the parameters, a marker is `?` or `? type`; `SQLDescribeParam` fails without a type |
//! | `BINDINGS marker, …` | like `PARAMS`, and the result set shows what was bound to them |
//! | `PARTS KNOWN` | `SQLGetData` returns long values in parts and tells the remaining length (default) |
//! | `PARTS UNKNOWN` | in parts, with `SQL_NO_TOTAL` as the length of all but the last one |
//! | `PARTS SINGLE` | every call returns the value from its beginning |
//! | `LENGTH n condition…` | `SQLGetData` reports the length `n`, or `NO_TOTAL`, whatever it returns |
//! | `SLEEP n` | execution takes `n` milliseconds, `SQLCancel` interrupts it |
//! | `FAIL function condition… diagnostic, …` | the function returns `SQL_ERROR` |
//! | `WARN function condition… diagnostic, …` | the function returns `SQL_SUCCESS_WITH_INFO` |
//!
//! - A column is `name type`, with a name in double quotes if needed, followed by any of `UNSIGNED`, `NAMED 'type name'`
//!   and `VERBOSE n` for `SQL_DESC_TYPE`.
//! - A type is the name of an ODBC type without `SQL_` or `SQL_TYPE_`, or any number, with an optional
//!   `(precision[, scale])`. Types of particular drivers are `SS_TIME2`, `SS_TIMESTAMPOFFSET`, `SF_TIMESTAMP_LTZ`, `_TZ`
//!   and `_NTZ`, `DB2_BLOB`, `DB2_CLOB` and `DB2_DBCLOB`.
//! - A function is written without a `W`, with an optional argument in parentheses: the attribute, descriptor field, info
//!   type, option or completion type, as a number or constant, such as `SQLEndTran(SQL_ROLLBACK)`.
//! - Conditions are `COLUMN n` (also for parameters), `ROW n` and `CALL n`, the n-th call that meets the others.
//! - A diagnostic is `'SQLSTATE' native-error 'message'`.
//!
//! | Value | Meaning |
//! |---|---|
//! | `NULL` | NULL |
//! | `-1.5`, `1e10` | a number of any size |
//! | `'text'`, `x'00ff'` | text and binary data |
//! | `w'0041 D800'` | text as UTF-16 code units, which can be invalid |
//! | `d'2020-01-02'`, `t'03:04:05.123456789'` | a date and a time |
//! | `ts'2020-01-02 03:04:05.5'`, `ts'2020-01-02 03:04:05 +01:30'` | a timestamp, with an offset if needed |
//! | `g'00112233-4455-6677-8899-aabbccddeeff'` | a GUID |
//! | `num(12345, 2[, 9])` | a `SQL_NUMERIC_STRUCT` with this unscaled value, scale and precision |
//! | `repeat('ab', 1000)` | repeated text or binary data |
//! | `rownum` | the number of the row, from 1 |
//!
//! Values are converted to the C type that the application asks for, a value that does not fit is an error as ODBC
//! defines it. Numbers take the scale of the application row descriptor if it is set, `num` never does.
//!
//! # Other SQL
//!
//! Texts that start with `CREATE`, `DROP`, `INSERT`, `UPDATE` or `DELETE` are accepted and affect one row, or none for the
//! first two. Any `?` outside of quotes and comments is a parameter. Everything else is a syntax error, unless there is a
//! definition for it.
//!
//! # Commands for the driver
//!
//! These statements are not recorded and no rule applies to them.
//!
//! - `DEFINE 'INSERT INTO t' AS clauses`: statements that start with this text behave as the clauses say. The latest
//!   definition that matches is used. The types of `PARAMS` are repeated if a statement has more markers, and `CALL`
//!   counts over all statements.
//! - `DEFINE CONNECTION AS clauses`: `FAIL`, `WARN` and `LENGTH` apply to all calls on the connection, including
//!   `SQLEndTran`, `SQLSetConnectAttr`, `SQLGetConnectAttr` and `SQLAllocHandle(SQL_HANDLE_STMT)`.
//! - `UNDEFINE`: removes all definitions.
//! - `JOURNAL`: a result set `seq, call, detail, parameters` of the calls so far: attributes, transactions, preparation,
//!   execution with the values of the parameters, bindings, descriptor fields, `SQLGetData`, `SQLFreeStmt`, `SQLCancel`.
//! - `CLEAR JOURNAL`
//!
//! # Limits
//!
//! Row and parameter arrays, output parameters and data at execution are refused. Setting a descriptor field unbinds the
//! column as ODBC defines, but `SQLBindCol` keeps a precision and scale that were set before, as real drivers do.

mod api;
mod buffer;
mod connection;
mod descriptor;
mod handle;
mod journal;
mod lexer;
mod names;
mod script;
mod statement;
mod value;
