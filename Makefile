.PHONY: all configure debug release test test_debug test_release unittest format-fix format-check clippy clean clean_all

PROJ_DIR := $(dir $(abspath $(lastword $(MAKEFILE_LIST))))

EXTENSION_NAME=odbc_scanner

# Mark the extension as C_STRUCT_UNSTABLE: DuckDB 2.x requires the _init_c_api_v2 entrypoint.
# Binaries load only in the exact TARGET_DUCKDB_VERSION.
USE_UNSTABLE_C_API=1
CAPI_VERSION=2

# The DuckDB build duckdb-neo pins in libduckdb-sys/.duckdb-release, built from commit 19ccf2504f. The SQL tests run
# against the build in DUCKDB_BUILD_DIR of the checkout in DUCKDB_SOURCE_DIR, which must report this version.
TARGET_DUCKDB_VERSION=v2.1.0-alpha62611
# A checkout inside the project, as the CI tools make, takes precedence over one next to it
ifneq ($(wildcard $(PROJ_DIR)duckdb/src/include/duckdb_v2.h),)
	DUCKDB_SOURCE_DIR?=$(PROJ_DIR)duckdb
else
	DUCKDB_SOURCE_DIR?=$(abspath $(PROJ_DIR)../duckdb)
endif
DUCKDB_BUILD_DIR?=$(DUCKDB_SOURCE_DIR)/build/reldebug

# No Python wheel matches TARGET_DUCKDB_VERSION, so the wheel only serves the configure helpers, and the SQL tests use
# DuckDB's own test runner instead of the Python one.
DUCKDB_TEST_VERSION=main

all: configure debug

# Include makefiles from DuckDB
include extension-ci-tools/makefiles/c_api_extensions/base.Makefile
include extension-ci-tools/makefiles/c_api_extensions/rust.Makefile

TARGET_INFO+=--package odbc_scanner

configure: venv platform extension_version

debug: build_extension_library_debug build_extension_with_metadata_debug
release: build_extension_library_release build_extension_with_metadata_release

clippy:
	cargo clippy --workspace --all-targets --locked -- -D warnings

format-fix:
	cargo fmt --all

format-check:
	cargo fmt --all -- --check

clean: clean_build clean_rust
clean_all: clean_configure clean
