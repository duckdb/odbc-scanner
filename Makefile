.PHONY: all configure debug release test test_debug test_release format-fix format-check clippy clean clean_all

PROJ_DIR := $(dir $(abspath $(lastword $(MAKEFILE_LIST))))

EXTENSION_NAME=odbc_scanner

# Mark the extension as C_STRUCT_UNSTABLE: DuckDB 2.x requires the _init_c_api_v2 entrypoint.
# Binaries load only in the exact TARGET_DUCKDB_VERSION.
USE_UNSTABLE_C_API=1
CAPI_VERSION=2

# The DuckDB build duckdb-neo pins in libduckdb-sys/.duckdb-release, built from commit 19ccf2504f.
TARGET_DUCKDB_VERSION=v2.1.0-alpha62611

# No Python wheel matches TARGET_DUCKDB_VERSION, so the wheel only serves the configure helpers, and `cargo test` runs
# the SQL tests.
DUCKDB_TEST_VERSION=main

all: configure debug

# Include makefiles from DuckDB
include extension-ci-tools/makefiles/c_api_extensions/base.Makefile
include extension-ci-tools/makefiles/c_api_extensions/rust.Makefile

TARGET_INFO+=--package odbc_scanner

configure: venv platform extension_version

debug: build_extension_library_debug build_extension_with_metadata_debug
release: build_extension_library_release build_extension_with_metadata_release

test: test_debug
ifeq ($(SKIP_TESTS),1)
test_debug test_release: tests_skipped
else
# Test the built extension file, with the database in ODBC_CONN_STRING if it is set. Plain
# `cargo test -p odbc_scanner_core` registers the functions in process.
test_debug:
	ODBC_SCANNER_EXTENSION=$(PROJ_DIR)build/debug/$(EXTENSION_FILENAME) cargo test --package odbc_scanner_core
test_release:
	ODBC_SCANNER_EXTENSION=$(PROJ_DIR)build/release/$(EXTENSION_FILENAME) cargo test --package odbc_scanner_core
endif

clippy:
	cargo clippy --workspace --all-targets --locked -- -D warnings

format-fix:
	cargo fmt --all

format-check:
	cargo fmt --all -- --check

clean: clean_build clean_rust
clean_all: clean_configure clean
