#!/bin/bash

# Downloads the driver that the last successful CI run on the main branch of duckdb-odbc built.
# Needs the GitHub CLI and a token in GH_TOKEN.

set -x
set -e

if [ -z "$1" ] || [ -z "$2" ]; then
  echo "Usage: $0 <platform> <directory>, for example: $0 linux-amd64 odbc"
  exit 1
fi

PLATFORM="$1"
DIRECTORY="$2"
REPOSITORY=duckdb/duckdb-odbc

# Only pushes: a pull request from a fork can have a branch called main too
RUN_ID=$(gh run list --repo "${REPOSITORY}" --workflow ODBC.yml --branch main --event push --status success \
  --limit 1 --json databaseId --jq '.[].databaseId')
if [ -z "${RUN_ID}" ]; then
  echo "Error: no successful run found on the main branch of ${REPOSITORY}"
  exit 1
fi

gh run view "${RUN_ID}" --repo "${REPOSITORY}" --json headSha,url
gh run download "${RUN_ID}" --repo "${REPOSITORY}" --name "odbc-${PLATFORM}" --dir "${DIRECTORY}"
unzip -q -o "${DIRECTORY}/duckdb_odbc-${PLATFORM}.zip" -d "${DIRECTORY}"
ls -laR "${DIRECTORY}"
