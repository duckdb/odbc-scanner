#!/usr/bin/env python3
"""Runs the SQL tests with DuckDB's own test runner, against a DuckDB build with the extension loaded.

The extension needs a DuckDB that no Python wheel provides, so the Python test runner of the CI tools cannot run
these tests. Arguments that are not listed below, such as test name patterns, are passed on to the runner.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--extension", required=True, type=Path, help="the .duckdb_extension file to test")
    parser.add_argument("--duckdb-source", required=True, type=Path, help="the DuckDB checkout")
    parser.add_argument("--duckdb-build", required=True, type=Path, help="its build, e.g. build/reldebug")
    args, forwarded = parser.parse_known_args()

    extension = args.extension.resolve()
    duckdb = args.duckdb_build.resolve() / "duckdb"
    test_extension = args.duckdb_build.resolve() / "extension" / "test" / "test.duckdb_extension"
    runner = args.duckdb_source.resolve() / "scripts" / "ci" / "run_tests.py"
    for path in (extension, duckdb, test_extension, runner):
        if not path.is_file():
            print(f"error: {path} does not exist", file=sys.stderr)
            return 1
    if not any(not argument.startswith("-") for argument in forwarded):
        forwarded.append("test/sql/*")

    with tempfile.TemporaryDirectory() as directory:
        # Every database of a test loads the extension, which makes `require odbc_scanner` pass; a failed load fails the test
        config = Path(directory) / "odbc_scanner.json"
        load = "LOAD '{}';".format(str(extension).replace("'", "''"))
        config.write_text(json.dumps({"description": "Loads the odbc_scanner extension", "on_init": load}))
        command = [
            sys.executable,
            str(runner),
            str(duckdb),
            "--test-extension",
            str(test_extension),
            "--working-directory",
            str(REPO_ROOT),
            "--test-root",
            str(REPO_ROOT / "test"),
            "--test-config",
            str(config),
            *forwarded,
        ]
        return subprocess.run(command, check=False).returncode


if __name__ == "__main__":
    sys.exit(main())
