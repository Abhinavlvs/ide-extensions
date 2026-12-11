#!/usr/bin/env bash
# Optional CI check: pipes the .sql files a test exported into the sqlite3 command line tool and counts the rows.
# Skipped (exit 0) when sqlite3 is not installed. The exported files carry no CREATE TABLE, so an untyped table with the
# column list of the first INSERT is created first (SQLite accepts columns without a type).
#
# Usage: scripts/check-sql-with-sqlite.sh <dir with .sql files> <expected rows>
set -euo pipefail

dir="${1:?usage: $0 <dir> <expected rows>}"
want="${2:?usage: $0 <dir> <expected rows>}"

if ! command -v sqlite3 >/dev/null 2>&1; then
  echo "skip: sqlite3 not found on this runner"
  exit 0
fi

shopt -s nullglob
files=("$dir"/*.sql)
if [[ ${#files[@]} -eq 0 ]]; then
  echo "FAIL: no .sql files in $dir"
  exit 1
fi

for f in "${files[@]}"; do
  # `INSERT INTO "t" ("a", "b") VALUES` -> table and column list from the first INSERT line.
  first="$(grep -m1 -a '^INSERT INTO ' "$f")"
  table="$(sed -E 's/^INSERT INTO ("([^"]|"")*") .*/\1/' <<<"$first")"
  cols="$(sed -E 's/^INSERT INTO "([^"]|"")*" (\(.*\)) VALUES.*/\2/' <<<"$first")"
  db="$(mktemp -d)/check.db"
  sqlite3 "$db" "CREATE TABLE $table $cols;"
  sqlite3 "$db" <"$f"
  got="$(sqlite3 "$db" "SELECT count(*) FROM $table;")"
  rm -rf "$(dirname "$db")"
  if [[ "$got" != "$want" ]]; then
    echo "FAIL $(basename "$f"): sqlite3 loaded $got rows, expected $want"
    exit 1
  fi
  echo "ok   $(basename "$f"): sqlite3 loaded $got rows"
done
