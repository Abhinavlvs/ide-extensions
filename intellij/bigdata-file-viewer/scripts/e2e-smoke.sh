#!/usr/bin/env bash
# Headless end-to-end smoke test in a real sandbox IDE.
#
# For each fixture, starts the sandbox IDE (./gradlew runIde, headless) with the plugin and its bundled sidecar, opens the
# file in the real editor (SmokeStarter, command "bdfv-smoke") and checks that
#   - the IDE printed "BDFV-SMOKE OK rows=<expected> columns=<expected>" (or, for the unreadable fixtures, the
#     expected error panel kind),
#   - for flat.parquet and flat.avro, after that: one filter (id between 2 and 4: 3 of 5 rows) and one export per format
#     (CSV, JSON, SQL multi-row, SQL single statement) of the filtered view; the script checks the BDFV-SMOKE FILTER and
#     EXPORT lines and the content of the four output files,
#   - idea.log of that run holds no exception or SEVERE entry that mentions this plugin.
# The IDE's own SEVERE "Problems found loading plugins" (bundled Ultimate-only plugins in a sandbox) is not ours and is ignored.
#
# Usage: scripts/e2e-smoke.sh [extra gradle args, for example -PplatformVersion=...]
# Needs JDK 21 and Rust (the sandbox bundles a release build of the sidecar). Takes about 15 s per file.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
plugin="$root/plugin"
fixtures="$root/fixtures"

# fixture | expected result: "<rows> <columns>" for a readable file, "error:<kind>" otherwise
cases=(
  "flat.parquet|5 5"
  "flat.avro|5 5"
  "nullable.parquet|4 6"
  "nullable.avro|4 6"
  "nested.parquet|3 4"
  "nested.avro|3 6"
  "logical.parquet|3 5"
  "logical.avro|3 5"
  "types.parquet|6 20"
  "types.avro|6 26"
  "zstd.parquet|6 6"
  "corrupt.parquet|error:corrupt"
  "unsupported_codec.parquet|error:unsupported_codec"
  "empty.parquet|error:empty"
  "empty.avro|error:empty"
)

# A fixture added to fixtures/ without an expectation here fails the run instead of being skipped silently.
for f in "$fixtures"/*; do
  name="$(basename "$f")"
  known=0
  for entry in "${cases[@]}"; do [[ "${entry%%|*}" == "$name" ]] && known=1; done
  if [[ "$known" -eq 0 ]]; then
    echo "FAIL $name: no expectation in scripts/e2e-smoke.sh"
    exit 1
  fi
done

# Content checks of one export directory (the filtered view: ids 2, 3 and 4). Prints the problems found.
check_exports() {
  local dir="$1" p=""
  [[ "$(wc -l <"$dir/smoke.csv" | tr -d ' ')" == "4" ]] || p+="smoke.csv does not have 4 lines (header and 3 rows); "
  [[ "$(sed -n 2p "$dir/smoke.csv" | cut -d, -f1)" == "2" ]] || p+="smoke.csv first row is not id 2; "
  grep -q '"id": *2' "$dir/smoke.json" || grep -q '"id":2' "$dir/smoke.json" || p+="smoke.json lacks id 2; "
  [[ "$(grep -o '"id": *[0-9]' "$dir/smoke.json" | wc -l | tr -d ' ')" == "3" ]] || p+="smoke.json does not hold 3 rows; "
  head -1 "$dir/smoke-multi.sql" | grep -q '^-- Standard SQL' || p+="smoke-multi.sql lacks the dialect comment; "
  grep -q '^INSERT INTO "smoke"' "$dir/smoke-multi.sql" || p+="smoke-multi.sql has no INSERT INTO \"smoke\"; "
  grep -q '^INSERT INTO "smoke"' "$dir/smoke-single.sql" || p+="smoke-single.sql has no INSERT INTO \"smoke\"; "
  # Optional: load the SQL into sqlite3 when it is installed (flat.* has only ids, strings, floats and booleans).
  if command -v sqlite3 >/dev/null 2>&1; then
    for f in smoke-multi.sql smoke-single.sql; do
      first="$(grep -m1 '^INSERT INTO ' "$dir/$f")"
      cols="$(sed -E 's/^INSERT INTO "([^"]|"")*" (\(.*\)) VALUES.*/\2/' <<<"$first")"
      db="$dir/$f.db"
      if sqlite3 "$db" "CREATE TABLE smoke $cols;" && sqlite3 "$db" <"$dir/$f"; then
        [[ "$(sqlite3 "$db" 'SELECT count(*) FROM smoke;')" == "3" ]] || p+="$f did not load 3 rows into sqlite3; "
      else
        p+="sqlite3 refused $f; "
      fi
    done
  fi
  echo "$p"
}

failures=0
cd "$plugin"
for entry in "${cases[@]}"; do
  file="${entry%%|*}"
  want="${entry#*|}"
  # A fresh log per run, so a finding belongs to exactly one fixture.
  find .intellijPlatform/sandbox -path '*log_runIde/idea.log*' -delete 2>/dev/null || true
  out="$(mktemp)"
  set +e
  exportdir=""
  extra=()
  if [[ "$file" == flat.* ]]; then
    exportdir="$(mktemp -d)"
    extra=("-PbdfvSmokeOut=$exportdir")
  fi
  ./gradlew runIde -PbdfvSmokeFile="$fixtures/$file" ${extra[@]+"${extra[@]}"} "$@" >"$out" 2>&1
  status=$?
  set -e
  line="$(grep -m1 '^BDFV-SMOKE' "$out" || true)"
  log="$(find .intellijPlatform/sandbox -path '*log_runIde/idea.log' | head -1)"
  problems=""

  if [[ "$want" == error:* ]]; then
    kind="${want#error:}"
    [[ "$line" == "BDFV-SMOKE FAIL error panel $kind:"* ]] || problems+="expected an error panel of kind $kind, got: ${line:-<no smoke line>}; "
  else
    read -r rows cols <<<"$want"
    [[ "$status" -eq 0 ]] || problems+="IDE exit code $status; "
    [[ "$line" == "BDFV-SMOKE OK rows=$rows columns=$cols "* ]] || problems+="expected rows=$rows columns=$cols, got: ${line:-<no smoke line>}; "
  fi

  if [[ -n "$exportdir" && "$want" != error:* ]]; then
    grep -q '^BDFV-SMOKE FILTER matched=3 ' "$out" || problems+="expected BDFV-SMOKE FILTER matched=3, got: $(grep -m1 '^BDFV-SMOKE FILTER' "$out" || echo '<none>'); "
    for fmt in csv json sql_multi sql_single; do
      grep -q "^BDFV-SMOKE EXPORT $fmt done" "$out" || problems+="no BDFV-SMOKE EXPORT $fmt done line; "
    done
    if [[ -z "$problems" ]]; then problems+="$(check_exports "$exportdir")"; fi
    # No temp file of the exporter may be left next to the outputs.
    if compgen -G "$exportdir/.bdfv-export-*" >/dev/null; then problems+="leftover export temp file; "; fi
    rm -rf "$exportdir"
  fi

  # Exceptions and SEVERE entries of this run that name the plugin (an expected error panel logs none).
  if [[ -n "$log" ]]; then
    ours="$(grep -E 'SEVERE|^\S*(Exception|Error)\b|^\s+at ' "$log" | grep -E 'bigdatafileviewer|bdfv|Bigdata File Viewer' | grep -v 'Problems found loading plugins' || true)"
    [[ -z "$ours" ]] || problems+="log mentions the plugin in an error: $(echo "$ours" | head -3 | tr '\n' ' '); "
  else
    problems+="no idea.log found; "
  fi

  if [[ -z "$problems" ]]; then
    echo "ok   $file: ${line#BDFV-SMOKE }"
  else
    echo "FAIL $file: $problems"
    failures=$((failures + 1))
  fi
  rm -f "$out"
done

if [[ "$failures" -ne 0 ]]; then
  echo "$failures smoke case(s) failed"
  exit 1
fi
echo "all ${#cases[@]} smoke cases passed"
