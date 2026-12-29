# DuckDB ODBC extension

[Extension documentation](https://duckdb.org/docs/current/core_extensions/odbc/overview).

[ODBC functions API reference](https://duckdb.org/docs/current/core_extensions/odbc/functions).

The extension is no longer compatible with older versions of DuckDB. To install the latest published version that is still binary compatible with DuckDB v1.2.0+ use the following command:

```sql
FORCE INSTALL 'http://nightly-extensions.duckdb.org/odbc_scanner/02132ae/v1.2.0/<platform>/odbc_scanner.duckdb_extension.gz'
```

Where the `<platform>` is one of:

 - `linux_amd64`
 - `linux_arm64`
 - `linux_amd64_musl`
 - `linux_arm64_musl`
 - `osx_amd64`
 - `osx_arm64`
 - `windows_amd64`
 - `windows_arm64`

To install the latest available version on DuckDB v2.0+ use:

```
FORCE INSTALL odbc FROM core_nightly;
```

## Building

The extension is written in Rust on top of [duckdb-neo](https://github.com/duckdb/duckdb-rs) and laid out like the [Rust extension template](https://github.com/duckdb/extension-template-rs). No DuckDB build is needed.

Dependencies:

- Rust
- Python3
- Python3-venv
- GNU Make
- unixODBC, to run the extension and its tests. It is loaded on first use and not needed for building.

```shell
git submodule update --init
make configure
make debug
```

`make configure` sets up a Python venv with the helpers of `extension-ci-tools`. `make debug` writes the extension to `build/debug`, `make release` an optimized one to `build/release`. An extension file only loads in the DuckDB version it was built for, `TARGET_DUCKDB_VERSION` in the `Makefile`.

The workspace has these crates:

- `crates/core`: the functions of the extension.
- `crates/native`: the entrypoint of the loadable extension.
- `crates/odbc-defs`: the types and constants of ODBC.
- `crates/mock-driver`: an ODBC driver for the tests that imitates other database drivers and their failures.

## Testing

```shell
make test
```

This runs the unit tests, the tests in `crates/core/tests` and the SQL files in `test/sql` against `build/debug`, with a DuckDB library that the build downloads. `make test_release` tests the release build. `cargo test -p odbc_scanner_core` runs the same tests without building an extension file, `ODBC_MOCK_DRIVER` has to name the mock driver then.

Without further settings only the mock driver is used. Set `ODBC_CONN_STRING` to add the tests for a real database:

```shell
ODBC_CONN_STRING='Driver={PostgreSQL Driver};Server=127.0.0.1;Username=postgres;Password=postgres;' make test
```

The driver name selects the directory in `test/sql`, so it must be registered as `<DBMS> Driver`, see `resources/scripts/write_odbcinst_ini.sh`. `SQL_FILES=copy` limits the SQL tests to files with `copy` in their path. The language of the mock driver is described in `crates/mock-driver/src/lib.rs`.
