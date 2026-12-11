# Testing

What is tested, how to run it, what was measured and which defects the tests
found. Two sections: the Rust sidecar and the Kotlin plugin.

## Sidecar

All commands run from `intellij/bigdata-file-viewer/sidecar`.

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings
cargo test                      # about 45 s on the author's machine (debug build); CI time not measured
cargo deny check
cargo llvm-cov --summary-only   # coverage (cargo install cargo-llvm-cov; rustup component add llvm-tools-preview)
```

### Test files

| File | What it does |
|---|---|
| `tests/matrix.rs` | Every readable fixture (Parquet and Avro: flat, nested, nullable, logical, types; Parquet only: zstd), every column, sorted ascending, descending and off through `Session`. Asserts: result is a permutation, nulls last, ties keep file order, numeric columns are monotonic, descending is the reverse of ascending, off restores file order. Also pins the rendered values of the `types` fixtures (NaN, inf, empty, multi-byte, emoji, long string, timestamps with and without zone, decimal, bytes, struct, list, map, all-null, Float16, UInt64, enum, union, fixed, uuid, time, recursive type). |
| `tests/sort_prop.rs` | `proptest`: `sorted_indices` against a reference model (Int64, Float64 with NaN, +-inf and -0.0, strings with multi-byte text, bool; random nulls and many duplicates). 128 cases each; `PROPTEST_CASES` raises it. |
| `tests/mutation.rs` | Flips, zeroes, fills and truncates bytes of every fixture (also every 7th truncation length of four fixtures) and runs open, page, sort of each column and `load_all` in a thread with a 30 s limit. Passes on a typed error or success; a panic or a hang fails. `BDFV_FUZZ_ITERS` sets the count (default 40 per fixture); `mutation_heavy` (`--ignored`) does 2,000 per fixture. |
| `tests/stress.rs` | 1,000 randomised command sequences against the real binary (`BDFV_STRESS_SEQS` to change), half pipelined and half one at a time: open (good, bad, twice), page before open, sort (good, unknown column, off), cancel, `load_all`, garbage lines, close. Checks one reply per command, queued replies in send order, every frame parses, an Arrow frame follows exactly the page replies and decodes, outcomes match a model of "is a file open", clean exit 0, no stray bytes on stdout. |
| `tests/midread.rs` | Unix only. File deleted, truncated (several cut points) or replaced (same format other layout, other contents) after `open` loaded the first rows: `load_all` answers with a typed reply, loaded rows stay readable, sort still works, process stays alive. |
| `tests/avro_schemas.rs` | Avro files built in the test: multi-type union as JSON text with escapes, top-level non-record schema, nanosecond timestamps, empty record, over-wide decimal, damaged block headers (negative count, varint too long, cut inside a block, cut inside a header), a header map written with a negative count, not-Avro input. |
| `tests/server.rs` | `Server` in process: non-command input, commands after shutdown, the exit hook, a broken stdout, frame round trip. |
| `tests/parquet_reader.rs` (ZSTD) | `zstd.parquet` (real ZSTD, default level; string, int, nullable, struct, list) decodes to the same cells as the same batches written uncompressed; sorts through `Session`; a ZSTD page whose header claims 256 MiB + 1, 1 GiB or `i32::MAX` uncompressed bytes (header patched in place) is refused as `corrupt` before any allocation, and a claim exactly at the cap passes the header check. `unsupported_codec.parquet` now has a BROTLI footer. |
| `tests/render.rs`, `tests/avro_reader.rs`, `tests/parquet_reader.rs`, `tests/session.rs`, `tests/sort.rs`, `tests/protocol.rs`, `tests/fixtures.rs` | Existing unit and protocol tests, extended for Float16 and nested JSON text. |
| `tests/filter.rs`, `tests/filter_prop.rs` | The filter engine over the fixtures and hand-built batches: every operator per type, null and NaN never matching, int64 above 2^53 compared exactly, timestamps with and without a zone, nested columns filtered on their rendered text (no cut at the display limit), case-insensitive text, cancel between chunks; `proptest` against a reference model. |
| `tests/export.rs`, `tests/export_prop.rs`, `tests/export_common/` | The CSV, JSON and SQL writers: goldens, round trips through a strict CSV parser, `serde_json` and a strict SQL tokeniser, hostile content (quotes, newlines, NUL, backslash, formulas, emoji), every option, windows over a sorted and filtered view, cancel. `export_prop.rs` writes random batches (text, int64, float64 including NaN, infinities and subnormals, bool) as CSV, JSON and SQL and parses them back; `PROPTEST_CASES` raises the count, and the seed of a past failure is in `export_prop.proptest-regressions`. |
| `tests/export_files.rs` | `export_to_file` and `export_text`: temp file name and mode, rename, overwrite refused or allowed, symlink and non-regular targets, the open file by path alias, by hardlink and by case alias, a stale temp file in the way, no file left after an error or a cancel, the text cap. |
| `tests/protocol.rs` (filter, export) | `filter` then `page` over stdio, cancel during a filter, `export` progress frames then the final reply, `export_text` with `max_rows`. |
| `tests/large.rs` | `#[ignore]`d, serialised. See "Large files" below. |

The `types` fixtures are not identical in both formats where a format cannot
express a type. Enum, multi-type union, fixed, uuid and the time-of-day types
(`time-millis`, `time-micros`) exist only in `types.avro`: Parquet via Arrow
has no enum or union. Parquet can express time of day (`TIME` logical type), but
the Parquet `types` fixture was not given such columns, so time is only tested
through Avro; that is a gap, not a format limit. Float16
and UInt64 exist only in `types.parquet` (Avro has neither). Everything else is
in both.

Fixtures: `types.parquet` and `types.avro` were added to `fixtures/` (new files,
nothing existing changed). `gen_fixtures` writes them. Parquet output is
byte-for-byte reproducible; Avro output is not, because the Avro writer picks a
random sync marker for every file, so only new Avro fixtures were copied into
`fixtures/` and `flat.avro` and the other existing ones were left alone.

### Line coverage

`cargo llvm-cov`, whole test run, ignored tests not included.

| Module | Before | After |
|---|---|---|
| `avro_reader.rs` | 69.0% | 92.4% |
| `parquet_reader.rs` | 91.7% | 94.2% |
| `reader.rs` | 100% | 100% |
| `render.rs` | 82.5% | 96.5% |
| `sort.rs` | 91.3% | 91.3% |
| `session.rs` | 97.4% | 95.1% |
| `protocol.rs` | 67.7% | 89.4% |
| `error.rs` | 31.3% | 100% |
| `main.rs` (not in the target list) | 52.8% | 52.8% |
| all sidecar sources incl. `gen_fixtures` and test support | 79.9% | 93.6% |

`session.rs` went down a little because the lookahead branch was removed from
the main path and its fallback (total unknown) is no longer reached by a test.

Intentionally uncovered:

- `protocol.rs`: `write_frame` rejecting a payload over 4 GiB (needs that much
  memory); the `catch_unwind` fallback in the worker (the readers now turn
  panics into `Corrupt` first, so nothing in the worker panics); the 10 s drain
  grace after end of input (needs a command that runs that long); an Arrow IPC
  write error on a page (cannot be provoked from valid rows).
- `main.rs`: the over-long-line and invalid UTF-8 branches. `tests/protocol.rs`
  exercises them, but those runs kill the child, so the profile data is not
  written and they do not count. Coverage tooling gap, not an untested path.
- `sort.rs`: more than 2^32 rows, and the single-column projection failing.
- `avro_reader.rs`: `Cancelled` inside the per-record loop (needs a race; the
  ignored `avro_cancel_during_open_is_prompt` covers it), `BigDecimal` and
  `Duration` schemas (the pinned Avro crate cannot write them), a negative
  length in the header (the Avro decoder rejects the file before the row-count
  scan sees it), and a few `map_err` arms on Arrow builders that only fail for
  inconsistent internal state.
- `parquet_reader.rs`: the `Io` arms of error mapping for a failing disk, and
  the cancel check between batches (needs a mid-read race; there is a test hook
  for the row-group case in `tests/parquet_reader.rs`).
- `render.rs`: the "cannot widen Float16" fallback (the cast cannot fail).

### Limits

All limits are constants in `sidecar/src/limits.rs`, tested in
`tests/limits.rs` (and the unit tests of `parquet_reader.rs`, `avro_reader.rs`).
The inputs are generated by the tests; none is committed.

| Limit | Value | What happens at the limit |
|---|---|---|
| Rows loaded by `open` | 2,000,000 (`BDFV_CAP_ROWS`) | `capped = true` |
| Bytes loaded by `open` | 512 MiB of decoded Arrow (`OPEN_BUDGET_BYTES`) | loading stops; `loaded < rows`, `capped = true`, so the plugin shows "sorted over first N of M rows" |
| Rows loaded by `load_all` | 10,000,000 | `capped` stays true if the file has more |
| Bytes held after `load_all` | 1 GiB (`LOAD_ALL_BUDGET_BYTES`), rows already held included | as for `open`. Below 2 GiB so no Utf8 or Binary column overflows 32-bit offsets when chunks are joined |
| Chunk read | aims at 16 MiB: 1 row first (or sized from the bytes per row already held, for `load_all`), then sized from the measured bytes per row, growth at most 8x per chunk, 1 to 8192 rows | the byte budget is passed by at most one chunk of rows *like the ones already measured*; see Overshoot below |
| One `read_range` call (Parquet) | the decoder batch is `16 MiB / (largest bytes per row seen, starting from the footer's uncompressed size per row)`, at most 1024 rows and the rows asked for; after a batch the call stops once it holds 64 MiB and returns the rows it has | the caller continues from where they end. The check runs after a batch, so it does not bound one batch |
| `page` frame | 64 MiB of payload (`PAGE_BUDGET_BYTES`) | the per-cell cap (10,000 chars) is lowered for that page (aim: 10% under the budget, never below 8 chars); cells keep the `…` mark and all requested rows are returned |
| Largest frame written | 240 MiB (`MAX_FRAME_BYTES`) | the page is refused with an `io` error. The plugin buffers at most 256 MiB per frame and, for a larger page frame, drains it without buffering and fails only that request, so this never reaches it |
| Schema nesting | 64 levels of struct, list or map (`MAX_SCHEMA_DEPTH`), checked on the Arrow schema of both formats | `corrupt`: "nesting too deep: ... (limit 64)" |
| Parquet footer groups | 129 (`2 * 64 + 1`), checked on the raw Thrift footer before the parquet crate builds its recursive schema tree. The scan fails closed: field 2 is the schema whatever its compact type (list or set, anything else is refused), it may repeat, `num_children` may be i8, i16, i32 or i64, a footer it cannot parse or over 256 MiB is refused | same error, or `corrupt` "parquet footer has a shape the viewer cannot check". A list takes two group levels in Parquet |
| Avro schema expansion | 100,000 nodes and 128 levels once every reference to a named type is written out (`MAX_SCHEMA_NODES`, `MAX_AVRO_SCHEMA_DEPTH`) | `corrupt`: "avro schema is too large ..." or "nesting too deep ..." |
| Avro value nesting | 128 decode levels (`AVRO_DECODE_DEPTH`; the library default is 32). A linked list takes 3 levels per node, so about 40 nodes | `corrupt`: "nesting too deep: a value nests more than 128 levels (limit 128)" |
| Worker stack | 32 MiB (`WORKER_STACK_BYTES`) | sized for the Avro depth above; 128 levels need more than the 2 MiB of a default test thread in a debug build, so the Avro depth tests run on a thread with this stack |

Memory is not the budget. The budgets count decoded Arrow bytes; the RSS is
higher because the chunks and the joined columns coexist while loading.
Measured with the release binary (Apple M4 Pro, macOS, 2026-12-11), file made
with `pocgen dict fat60.parquet 100 62914560` (100 rows of one 60 MiB value,
a 60 MB file):

| Step | Rows loaded | Decoded bytes | Budget | Peak RSS |
|---|---|---|---|---|
| `open` | 9 of 100, capped | 540 MiB | 512 MiB | not measured alone |
| then `load_all` | 18 of 100, capped | 1.08 GB | 1 GiB | 2.27 GB |

Before the fix the same file loaded 16 rows at `open` (about 960 MiB against
512 MiB, 1.08 GB RSS) and about 1.9 GiB after `load_all` (4.0 GB peak RSS). The
other files: `dict_bomb.parquet` (1 MiB x 1000 rows) 399 rows, 866 MB RSS; the
20-column `wide.parquet` 1.25 GB RSS. So peak RSS is about 2 to 2.2 times the
bytes held, up to 2.5 times with the page rendered on top.

Overshoot. The budget stops loading after the chunk that crosses it, and a
chunk is sized from rows already read. That bounds the overshoot to one chunk
(at least one row, normally 16 MiB) for files whose rows look alike: the file
above overshoots by one 60 MiB row. It does not bound a file whose rows are
small first and huge later: the chunk sized from the small rows reads the huge
rows in one call. Measured, 100,000 one-byte rows followed by 100 rows of
8 MiB in one row group (a 8 MB file): `open` loaded all 100,100 rows (800 MiB
against a 512 MiB budget, not capped) and the peak RSS with `load_all` and a
page was 2.23 GB. The worst case is the huge rows inside one decoder batch (at
most 1024 rows) or one chunk (at most 8192 rows) times their size; the 64 MiB
per-call stop only runs between batches. This is not bounded and is not fixed:
reading row by row would cost every normal file. A Parquet column chunk is also
decompressed a page at a time by the parquet crate, which the budgets do not
limit: a gzip bomb inside one page is not bounded here (snappy and zstd pages are capped at 256 MiB by the page header
check, see `docs/security.md`).

Page memory. `Session::try_page` renders 25 rows at a time at the full
10,000-char cap and joins them before the 64 MiB budget cuts the cells, so one
page peaks at about twice the uncut page (500 rows x columns x up to 10,000
chars); for the 20-column CJK file that is a few hundred MB on top of the
loaded rows. A page that cannot be gathered or joined is an `io` error reply
(the plugin shows it as a failed page and retries on request), not an empty
page.

`BDFV_CAP_ROWS` is a test hook that the shipped binary also reads (it lets the
plugin tests force a capped file). It is production-visible: anyone who can set
the sidecar's environment can lower the cap. It has no other effect, but it is
a hook and not a setting. The byte budgets have no environment override; the
tests call `Session::open_limited` and `load_all_limited` instead.

### Protocol strictness

`page` requires `limit >= 1` (a missing, zero, negative or non-integer limit is
an `io` error) and an `offset` that is absent (0) or a non-negative integer.
`sort` with a column requires `dir` to be exactly `"asc"` or `"desc"`; anything
else, including a missing `dir`, is an `io` error. `sort` without a column
clears the sort and ignores `dir`. The plugin always sends `limit`, `offset`
and `dir` (`SidecarClient.page`/`sort`). Tests: `page_needs_a_limit_of_at_least_one`,
`sort_needs_an_explicit_asc_or_desc_with_a_column` in `tests/server.rs`.

### Large files

All `#[ignore]`d and serialised by one lock. Run with
`BDFV_LARGE_DIR=<scratch> cargo test --release --test large -- --ignored --nocapture <name>`.
Machine: Apple M4 Pro, 48 GB, macOS, release build, 2026-12-11. Single runs.

The two budgets measured in Task 11 were re-run and still hold:

| Test | Result |
|---|---|
| `ten_million_rows_open_within_budget` (10M Parquet) | open 1.02 s after the fix (1.34 s before; budget 10 s), late page 2.1 ms (budget 1 s), peak RSS 306 MB (budget 1.5 GB) |
| `avro_load_at_cap_is_linear` | open 1M 0.39 s, 2M 0.79 s; `load_all` 1M 0.40 s, 2M 0.78 s |
| `avro_cancel_during_open_is_prompt` (5M rows) | cancelled 1.2 ms after the cancel |

New in Task 14:

| Test | Result |
|---|---|
| `avro_one_million_rows_open_scroll_and_sort` | open 0.79 s (budget 10 s), page 999,900 under 1 s, sort by `tag` desc 124 ms, peak RSS 180 MB |
| `wide_rows_500_columns` (500 columns, 100,000 rows, 101 MB on disk) | open 0.75 s, RSS 607 MB; full 500-row page (250,000 cells) 2.6 ms, 2 MB of Arrow; last page 0.8 ms and a page past the end is empty; sort desc by Int64, string, Float64 and Int32 columns 4 to 10 ms; peak RSS 613 MB |
| `wide_rows_capped_load_all_and_cancel` | cap 20k: sort at cap 1.7 ms; `load_all` to 100k rows 0.67 s when measured in Task 14, 2.18 s after the byte-budget fix (smaller first chunks: the chunk is sized from the bytes per row, so 500-column rows are read in more, smaller calls; a measured slowdown, not a regression nobody noticed), RSS 696 MB; cancel during `open` 2.3 ms and during `load_all` 2.1 ms, both reply `cancelled`, session usable afterwards |
| `one_huge_cell` (one 64 MB cell in 1,000 rows) | open 0.66 s, RSS 265 MB; the page holding the cell is 26 KB and the cell is cut to 10,001 chars; sort asc and desc on that column under 1 ms; peak RSS 266 MB |
| `sort_at_cap_and_load_all_budget` (10.2M rows, over the 10M budget) | open at the 2M cap, capped; sort by `tag` desc at the cap 303 ms, rows past 2M unreachable; cancel during `load_all` 2.4 ms and the 2M rows and sort are unchanged; `load_all` 8.2 s, 10,000,000 loaded and still capped; last loaded row reachable (page 1.9 ms), row 10,000,000 is not; peak RSS 1,531 MB with the sort active |

Filter and export (task 9), same machine, release build, single runs, `BDFV_LARGE_DIR=<scratch> cargo test --release --test large -- --ignored --nocapture <name>`
(the lines starting `BUDGET` are the numbers below):

| Test | Budget | Result |
|---|---|---|
| `filter_and_sort_two_million_rows_within_budget` (2M-row `--large` file) | each filter under 20 s, sort under 20 s, page under 5 s, peak RSS under 1.5 GB | filter `contains "row-9"` (111,111 matches) 39 ms; `between` on `id` (1,000,000 matches) 9 ms; sort of the 1M filtered rows by `rnd` 160 ms; a page at row 999,900 of that view 0.5 ms; a filter with a sort active 39 ms; peak RSS 339 MB |
| `export_two_million_rows_csv_and_json_streams_within_budget` | each export under 120 s, peak RSS under 1.5 GB, only the two outputs left in the folder | CSV 1.27 s (190 MB, 13 progress frames), JSON 1.86 s (294 MB, 18 frames); RSS 303 MB before and 304 MB after, peak 304 MB, so the export is streamed |
| `export_cancel_is_prompt_and_leaves_no_files` | cancel answered within 2 s, folder empty | cancel 300 ms into a CSV, a JSON and a multi-row SQL export of 2M rows: replies `cancelled` after 3.8 ms, 10.2 ms and 3.5 ms, no file and no temp file left, the session still pages |
| `filtered_export_of_big_text_rows_stays_near_the_loaded_size` (400 rows of 1 MB text, filter `id >= 0`, export CSV, JSON, multi-row SQL and `export_text`) | the exports add under 256 MB to the peak RSS of open plus filter | final fix wave: open plus filter alone peaks at 842 MB; with the exports 858 to 860 MB (three runs), each export about 0.5 s (400 MB). Before the fix (fixed 4,096-row windows, the whole window's text built before writing) the same run peaked at 2,250 MB |
| `sql_export_of_the_wide_row_file` (500 columns, 100,000 rows) | each export under 120 s, peak RSS under 1.5 GB | multi-row 4.1 s (490 MB), one INSERT per row 4.9 s (874 MB); peak RSS 761 MB (the wide file itself is about 600 MB resident). With `BDFV_SQL_KEEP_DIR=<dir>` the files are kept, and `scripts/check-sql-with-sqlite.sh <dir> 100000` loaded both into `sqlite3` (100,000 rows each) |

The CI `long-tests` job runs all of these (`--ignored`) and then pipes the SQL files into `sqlite3` if it is installed.

The over-budget run confirms the earlier note: with a sort active, `load_all`
to the 10M budget peaks at about 1.5 GB of sidecar memory.

Sorting is not cancellable (documented in `large-files.md`), so "cancel during
sort" is covered only as "the sort finishes and the reply is ok" by
`measure_report`.

### Defects found and fixed

Each has a regression test.

1. **Parquet Float16 broke page decoding in the plugin.** `render_for_display`
   passed Float16 columns through typed, and the Kotlin decoder accepts only
   32 and 64-bit floats. Float16 is now widened to Float32 (exact; NaN and the
   infinities are kept). Tests: `half_float_is_widened_to_float32_...`,
   `half_float_inside_a_list_renders_as_text` in `tests/render.rs`, and the
   `f16` column in `tests/matrix.rs`. Commit `fix(sidecar): widen Parquet
   Float16 ...`.
2. **Avro unions and recursive types inside a struct, list or map were shown
   as an escaped string** (`{"next":"{\"v\":1}"}`). They are now embedded as JSON
   (`{"next":{"v":1}}`). The Avro reader marks such fields with the metadata key
   `bdfv.json_text` and the renderer writes them as is. Tests:
   `json_text_fields_are_embedded_not_quoted`, the `tree` column in
   `tests/matrix.rs`.
3. **A decoder panic on a damaged Parquet footer.** Found by the mutation test:
   flipping a bit in `logical.parquet` made the parquet crate panic ("column
   start and length should not be negative"). The protocol layer caught it and
   answered `io` ("internal error"); at the reader level it unwound. The
   readers are now wrapped (`reader::guard`) and report `corrupt`. Regression:
   `tests/data/negative-column-offset.parquet` in `tests/mutation.rs`. That file
   is `fixtures/logical.parquet` with one bit flipped: byte offset 925 (of 1626,
   inside the footer) changed from `0xd2` to `0xd3` (single bit flip, mutation
   method 1, found as mutation #648 of that fixture in the default sequence).
   The catch is blanket by design: the format libraries can panic in many places
   on damaged input and cannot be enumerated, and a panic must not take the
   sidecar down or leave the plugin waiting. The cost is that an unrelated bug
   inside a reader would also surface as `corrupt`; to keep that diagnosable
   `guard` writes `bdfv-sidecar: reader panicked, reporting corrupt: <message>`
   to stderr (the default panic hook prints the location just before it).
   Tests: `a_caught_decoder_panic_is_logged_to_stderr`, `panic_payloads_are_described`.
4. **Avro `load_all` after a capped `open` decoded the file twice.** `open` read
   one lookahead row to learn whether the file was capped; that moved the Avro
   cursor past the loaded rows, so the next `load_all` reopened the file and
   skipped from the start (and read from the path, not the open file). The
   count now comes from the known total, with the lookahead kept only for an
   unknown total. Regression: `avro_load_all_continues_the_open_decoder_...` in
   `tests/midread.rs`. Effect: Avro `load_all` after the default 2M-row
   `open` on a 5M-row file went from 1.8 s to 1.25 s (the 2M rows are no longer
   decoded a second time). The linear-load guard `avro_load_at_cap_is_linear`
   never saw it because it opens with a 1,000-row cap.
5. **`cargo deny` failed on a yanked crate** (`spin 0.10.0`, pulled in by
   `apache-avro`). Updated to 0.10.1 in `Cargo.lock` and `THIRD_PARTY_NOTICES.md`.

6. **Memory amplification: the cap counted rows, not bytes** (review M-1). A
   1 MiB dictionary value repeated over 1000 rows in a 1 MB file took 1.06 GB
   RSS; four such columns 1.9 GB. Fixed in two parts: the reader's batch size
   and chunk size now follow the measured bytes per row (the dictionary
   expansion happens per batch, so small batches bound the transient), and
   `open` and `load_all` stop at a byte budget (see Limits). Measured with the
   release binary on the review's files: `dict_bomb.parquet` 399 of 1000 rows
   loaded, RSS 866 MB (was 1.06 GB), `dict_bomb4k.parquet` 399 of 4000 rows,
   RSS 866 MB (was 2.8 GB and an Arrow offset overflow). Tests:
   `a_dictionary_bomb_stops_loading_at_the_byte_budget`,
   `four_wide_columns_stop_at_the_byte_budget_too`,
   `load_all_respects_its_byte_budget_and_keeps_the_sort`,
   `a_file_under_the_budget_loads_in_full_and_is_not_capped` in `tests/limits.rs`.
   Not fixed: a gzip decompression bomb inside one Parquet page is
   still inflated whole by the parquet crate (snappy and zstd pages are capped at 256 MiB since ZSTD support).
7. **A 600 KB file gave a 300 MB page frame** (review M-2). 20 columns of
   10,000 CJK chars, a 500-row page: 300 MB, over the plugin's 256 MiB cap, so
   the plugin failed for good. The page is now cut to a 64 MiB budget by
   lowering the per-cell char cap for that page, and a frame over 240 MiB is
   refused with a typed error. The review's file now gives a 60.4 MB frame.
   Tests: `a_wide_page_is_cut_shorter_to_fit_the_budget` (scaled down, fast) and
   the `#[ignore]`d `the_wide_poc_page_is_under_64_mib` (the PoC itself, about
   700 MB of memory).
8. **A Parquet schema nested 512 deep aborted the process** (review L-1). The
   parquet crate builds the schema tree by recursion; a stack overflow cannot
   be caught. The raw footer is now scanned iteratively before the crate sees it
   (`Compact::schema_depth` in `parquet_reader.rs`), the Arrow schema of both
   formats is checked against 64 levels, and the worker has a 32 MiB stack.
   Verified with the release binary: depths 512, 1000 and 20,000 give
   `corrupt` and exit 0. Depth 100,000 cannot be written with the parquet
   writer (it overflows in the writer), so
   `a_file_with_a_hostile_footer_is_refused_before_the_library_sees_it` crafts the
   footer bytes for 200, 100,000 and 1,000,000 levels. The first version of the
   scan could be bypassed: the parquet crate reads `FileMetaData` field 2 and
   `SchemaElement.num_children` without checking their compact types, so a
   footer declaring the schema as a set, `num_children` as i8, i16 or i64, or
   the schema twice (shallow first, deep second) skipped the scan and still got
   a recursive tree built (stack overflow, exit 134, 1.2 MB file). The scan now
   treats field 2 as the schema whatever its type, accepts any integer type for
   `num_children`, reads every occurrence of field 2, reads schema elements as
   structs whatever the list header says, and refuses a footer it cannot parse
   (`a_footer_the_scan_cannot_read_is_refused_not_skipped`). The test crafts all
   six shapes at 200, 100,000 and 1,000,000 levels; the review's
   `d_10_200000`, `e_200000` and `dup_200000` files now give `corrupt`, exit 0,
   16 MB RSS. Other tests:
   `deep_parquet_schemas_give_a_typed_error_not_a_crash` (200, 512, 2000),
   `a_parquet_schema_at_the_limit_still_opens_and_renders`,
   `rendering_a_batch_at_the_depth_limit_fits_a_small_stack` (64 levels rendered
   on 512 KiB).
9. **Row-count sums could wrap on a hostile header** (review I-3). Parquet row
   group counts and Avro block counts are added with a 63-bit check and give
   `corrupt`. Tests: `row_counts_that_wrap_are_corrupt`,
   `block_counts_that_wrap_are_corrupt`,
   `a_header_with_huge_block_counts_is_corrupt_not_wrapped` (a real Avro header
   with three blocks of `i64::MAX` records).
10. **Ordinary recursive Avro records showed as corrupt from depth 10** (review
    I-2). The library limit of 32 decode levels (3 per list node) is now 128,
    and the message says what happened: "nesting too deep: a value nests more
    than 128 levels (limit 128)". Still bounded: depth 1000 and 100,000 give the
    error, no crash (release binary and tests). Tests:
    `a_recursive_avro_record_of_ordinary_depth_opens` (3, 10, 25, 40 nodes),
    `an_avro_value_nested_past_the_limit_is_a_typed_error_with_an_accurate_message`.
11. **Smaller items from the developer review.** `Session::page` logs to stderr
    when it returns an empty page because of an error (was silent). `dir` and
    `limit` are validated (see Protocol strictness). The stale `protocol.rs`
    concurrency comment now describes the one worker thread and its queue. The
    unused `serde` dependency is removed; the panic-message, JSON-escape and hex
    helpers exist once (`reader::panic_message`, `render::write_json_str`,
    `render::hex_of`); every public item is documented and
    `#![warn(missing_docs)]` keeps it so; `avro_reader::build` is split into
    `build_struct`, `build_list` and `build_map`.

12. **Avro named-type references expanded without bound** (review, pre-existing).
    `Node::from_schema` wrote every reference to a named type out inline. A 5 KB
    schema of 40 records each naming the previous one twice (`exp40.avro`) hung
    at 1.5 GB+ and 99% CPU; a 20,000-record chain (`chain20000.avro`) peaked at
    6.6 GB. The expansion now counts nodes (limit 100,000) and depth (128) and
    fails with `corrupt`, in milliseconds. Release binary: both give `corrupt`,
    exit 0; `chain20000.avro` still costs 200 MB RSS in the Avro library's own
    schema parser, before this code runs. Tests:
    `avro_named_type_references_cannot_expand_without_bound` (exp40, exp22,
    chain20000 generated in the test, under 5 s, plus a small shared-type schema
    that still opens).
13. **Budget overshoot** (re-review). Every `read_chunks` call started with a
    blind 16-row chunk and the Parquet decoder batch was up to 1024 rows
    whatever their size, so 60 MiB cells loaded 16 rows (960 MiB) at `open` and
    about 1.9 GiB after `load_all`. The first chunk is now one row, `load_all`
    seeds its chunk from the bytes per row already held, and the decoder batch
    is sized from the largest bytes per row seen. Numbers above (Memory).
    Tests: `huge_rows_overshoot_the_budget_by_one_row_not_sixteen`,
    `load_all_starts_from_the_measured_row_size` (4 MiB cells scaled down, fast);
    `small_rows_then_huge_rows_overshoot_is_bounded_by_the_huge_rows` documents
    the mixed case and asserts only that nothing exceeds the file. It is not a
    proof of a bound (there is none, see Overshoot).
14. **`page` no longer answers with an empty page when it cannot gather the
    rows.** `Session::try_page` returns an `io` error that the protocol sends
    as an error reply; `Session::page` (used by tests) still logs and returns
    an empty page.

Not changed, noted: a Parquet `UInt64` value above `i64::MAX` is passed typed
and the plugin's decoder rejects that page with its documented
`IllegalArgumentException`. Rows stay unreachable for that page. Rendering such
a column as text would fix it but changes the column type seen by the plugin.
Decided in the plugin half, without a sidecar change: the plugin now shows the exact
value (Plugin section, "Defects found and fixed", item 2).

### Not verified here

- Linux and Windows runs of the new tests (`midread.rs` is Unix only; the large
  tests' Linux RSS path was not run).
- The Avro `Cancelled`-in-loop branch and the 10 s drain grace, see above.
- `cargo test` time on CI hardware (45 s is the author's machine, debug build).

## Plugin

All commands run from `intellij/bigdata-file-viewer/plugin` unless noted. Corporate TLS proxy: see
`CLAUDE.md` (truststore through `-Dorg.gradle.jvmargs`).

```sh
./gradlew test                                   # builds the debug sidecar first
./gradlew test jacocoTestReport jacocoNonUiCoverage   # coverage report + 80% gate (build/reports/jacoco/test/html)
./gradlew verifyPluginProjectConfiguration verifyPlugin   # IDE matrix, see below
../scripts/e2e-smoke.sh                          # (from scripts/) headless sandbox IDE, every fixture
BDFV_FUZZ_ITERS=20000 ./gradlew test --tests '*ArrowDecoderMutationTest*'   # heavy decoder fuzz
./gradlew test --tests '*LargeFileTest*' -Dbdfv.large=true                 # opt-in, docs/large-files.md
```

### Test files

New in Task 14 (35 tests; the 79 earlier ones are unchanged apart from one that changed with a fix, see defect 2):

| File | What it does |
|---|---|
| `FixtureMatrixTest` | Opens every file in `fixtures/` through the real debug sidecar and `SidecarClient` (a test fails if a fixture is added and not listed). Unreadable ones must fail with `corrupt`, `unsupported_codec` or `empty`. Every readable one (Parquet and Avro: flat, nested, nullable, logical, types; Parquet only: zstd) is read through a `PagedTableModel` and compared with the pages; every column is sorted ascending, descending and off: permutation of the file's rows, nulls last, ties in file order, monotonic for integer, float (NaN block at an end), boolean and Utf8 keys (compared by UTF-8 bytes, as Rust does), off restores file order. 176 column sorts (88 columns, two directions). Also pins the Java class of every cell against the column type and the UInt64 above `Long.MAX_VALUE` case. |
| `ArrowDecoderMutationTest` | Truncates `flat-page.arrow` at every length, overwrites every byte four ways and flips every bit, then applies seeded random mutations (bit flips, runs, truncation, appended garbage, block swaps, huge length fields) to it and to one page captured from the real sidecar for each of the ten readable fixtures. Each case runs on a worker with a 20 s limit and must end in a page, `ArrowDecodeException` or the documented `IllegalArgumentException` (unsupported type); an `Error` (OutOfMemoryError, StackOverflowError) or a hang fails. `BDFV_FUZZ_ITERS` (default 300 per page) scales it; 20,000 per page (about 220,000 cases) ran clean in 15 s. |
| `SidecarLifecycleTest` | 40 rounds of 12 pipelined requests with the process killed after 0 to 39 ms: every request ends in a page or a typed error (never hangs), calls after the kill fail with `io`, nothing stays pending. Kill after each command of a session. 100 clients opened, used and disposed in a loop, then no `bdfv-sidecar` child process and no `bdfv-sidecar-*` thread left (polled with a deadline). 100 clients alive at once, all released by `dispose`. Dispose with 20 requests pending. A missing binary is a typed `io` error. |
| `FixtureEditorTest` | Real `FileEditorManagerImpl` (through `FileEditorManagerTestCase`; the light fixture's stub opens text editors only). Every readable fixture is opened with `openFile`: model values equal what a second client reads, status bar shows row count, column count and format, no banner, header click cycles ascending, descending, off and off restores file order. Corrupt, unsupported-codec (its footer says BROTLI) and the two empty fixtures show their error panel; Retry is disabled after one click, reopens, and the failed session's process is gone. Every fixture paints in the light and the Darcula look and feel. Closing the tab kills the process. Opening the same file twice gives the same editor and one sidecar. Two editors over one file are independent. A UInt64 above `Long.MAX_VALUE` shows in the grid. |
| `HtmlInjectionTest` | A cell, a column name and a tooltip holding `<html><img src=http://127.0.0.1:PORT/...>` are painted through the real grid, header renderer and tooltip; `html.disable` is set, no HTML view exists, and the local server sees zero connections (a control label proves the sensor works). Also status bar, error panel and banner, tooltip escaping, and bidi and control characters shown as `{U+XXXX}`. |
| `ErrorKindTest` | Wire names, unknown kind becomes `io` with the raw string kept, exhaustive titles. |
| `ProjectCloseTest` | A second, real project with the real editor manager: three grid editors open, `forceCloseProject`, every sidecar process is gone. |
| `SidecarClientTest` (added) | Reader failure keeps its cause; an oversized page frame fails only that request and the client survives; stderr drain caps lines and line length. |
| `SidecarLocatorTest` (extended) | Platform directory for every supported OS and architecture and the typed errors for others, override to a missing file, plugin directory before classpath resource, no binary names the bundled platforms, install into a path that is a file, a differing binary that cannot be replaced is never returned. |

`BigDataEditorTest`, `SidecarClientTest`, `PagedTableModelTest` and the others written earlier already cover the
capped notice and Load all, sort and page failure banners, cancellation, file-changed banner, copy, huge cells and the
theme colours; they are not repeated.

`scripts/e2e-smoke.sh` starts the sandbox IDE (`./gradlew runIde`, headless) with the plugin and its bundled release
sidecar for each of the 15 fixtures. For `flat.parquet` and `flat.avro` the same IDE session then applies one filter (`id` between 2 and 4: 3 of 5 rows) through
`BigDataEditor.applyFilter` and exports the filtered view once per format (`CSV`, `JSON`, `SQL: multi-row`, `SQL: one INSERT per row`) through
`BigDataEditor.startExport` (the real task path) into a temp folder; the script checks the `BDFV-SMOKE FILTER matched=3` and `BDFV-SMOKE EXPORT <format> done`
lines, the CSV (4 lines, first row id 2), the JSON (3 rows), the SQL (dialect comment, `INSERT INTO "smoke"`), that `sqlite3` (when installed) loads 3 rows from both SQL files, and that no `.bdfv-export-*` temp file is left. A command (`SmokeStarterEntry`, `idea bdfv-smoke <file>`) that lives in a separate dev-only plugin (`bdfv-smoke`, built by the `smokeJar` task and copied into the `runIde` sandbox only when `-PbdfvSmokeFile` is given; the distributable jar excludes its classes and `buildPlugin` fails if the zip holds them) opens the file with
the real editor and prints `BDFV-SMOKE OK rows=5 columns=5 status='... | 5 rows | 5 columns | Parquet'`; the script
checks the counts and that `idea.log` of that run holds no exception or `SEVERE` entry naming the plugin. The four
four unreadable fixtures must show their error panel kind. A headless IDE installs the test editor manager, so the smoke
creates the editor through the provider rather than `FileEditorManager`; tab handling is covered by `FixtureEditorTest`.
All 14 cases pass. The "Problems found loading plugins" `SEVERE` the
IDE logs for its bundled Ultimate-only plugins is not ours and is ignored by the script.

### Line coverage

JaCoCo (`jacocoTestReport`; `jacocoNonUiCoverage` fails the build under 80% for the five classes below). Lines, the
class and its nested classes.

| Class | Before | After |
|---|---|---|
| `PagedTableModel` | 96.8% (121/125) | 96.8% (121/125) |
| `SortState` | 100% (6/6) | 100% (6/6) |
| `SidecarClient` | 87.8% (151/172) | 90.1% (155/172) |
| `ArrowFrameDecoder` | 97.0% (64/66) | 100% (69/69) |
| `SidecarLocator` | 35.4% (29/82) | 90.6% (77/85) |
| all plugin classes | not measured | 90.3% (852/943) |

UI classes for reference: `BigDataEditor` 99.0%, `GridView` 100%, `StatusBarPanel` 97.8%, `ErrorPanel` 97.1%,
`EditorSession` 100%, `BigDataEditorProvider` 100%. `SmokeStarter` is 0% (it only runs inside the headless IDE; the
smoke script is its test).

Intentionally uncovered:

- `SidecarLocator`: `binaryPath` caching and the `PathManager` system directory (`extract`): tests use the
  `bdfv.sidecar.path` override, and `extractBundled` and `install` underneath are covered; the three `catch` arms that
  turn a failure reading the jar into "unknown"; the Windows branch of `install` that keeps an old binary when it cannot
  be replaced (needs a locked executable).
- `SidecarClient`: the `OpenInfo` and `LoadResult` parse failures (`malformed open reply`), which need a sidecar that
  answers `ok` without the fields; the reaper's `InterruptedException` arm; the stderr drain's `IOException` arms; the
  `RejectedExecutionException` arm in `enqueue` (a race with `dispose`).
- `PagedTableModel`: the out-of-range guards in `getValueAt`, the `CancellationException` rethrows in the fetch and sort
  jobs (a race with `dispose`), and turning a non-`ViewerException` failure into `io`.

### Plugin verification (`verifyPlugin`)

The matrix is in `build.gradle.kts` (`pluginVerification`) with the versions in `gradle.properties`. Resolved and run on
2026-12-11 (JetBrains Plugin Verifier, plugin zip with the host sidecar):

| IDE | Build | Result |
|---|---|---|
| IntelliJ IDEA 2026.2.5 (pinned, `platformVersion`) | IU-262.12573.28 | Compatible |
| IntelliJ IDEA 2026.2 (first release of the line `sinceBuild = 262`, the oldest the plugin claims) | IU-262.8665.258 | Compatible |
| IntelliJ IDEA 2026.2.6 (newest 2026.2 release) | IU-262.13037.15 | Compatible |
| PyCharm 2026.2.5 (not IntelliJ IDEA) | PY-262.12573.39 | Compatible |

The earlier two experimental usages (`Application.assertIsNonDispatchThread()` in `SidecarClient`) are gone, and
`failureLevel` now includes `EXPERIMENTAL_API_USAGES` and `INTERNAL_API_USAGES`, so a new one fails the build. The plugin depends only on
`com.intellij.modules.platform`, so PyCharm resolving it with no dependency problem is the evidence for the
IDE-agnostic claim. What was not run: the plugin was not started in PyCharm or the oldest build (verification only; the
smoke ran in the pinned IDEA), and no 2026.3 build is in the matrix (an EAP, 263.9005.22, was in the default set of the
first run, which failed on the smoke starter described below, so its compatibility verdict was never read).

### CI

`.github/workflows/intellij-bigdata-file-viewer.yml`:

- `sidecar` (Linux, macOS, Windows): `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`,
  and `cargo deny check` on Linux and macOS.
- `plugin` (Linux, macOS; needs `sidecar` and `build-sidecar`): one Gradle call for `test`, the coverage report and gate,
  `buildPlugin` with the five bundled sidecars (fails if the dev-only smoke command is inside the zip), then, on Linux only and once, `verifyPluginProjectConfiguration` and `verifyPlugin` with the IDE downloads cached
  (the matrix does not depend on the OS); then `scripts/e2e-smoke.sh` on both. Coverage reports are uploaded; the zip comes from Linux.
- `long-tests` (schedule, Mondays 03:17 UTC, and `workflow_dispatch` only): sidecar `--ignored` large tests with
  `BDFV_LARGE_DIR` (10M Parquet, 1M Avro, 500 columns, one huge cell, load_all budget), `BDFV_FUZZ_ITERS=2000`,
  `BDFV_STRESS_SEQS=10000` and `PROPTEST_CASES=5000` with `--include-ignored` for the mutation, stress and sort property
  tests, then the Kotlin `LargeFileTest` (`-Dbdfv.large=true`) and the decoder mutation test at 20,000 per page.
- A `concurrency` group cancels a superseded pull request run; action pins carry their full version in the comment
  (`checkout` v4.4.0, `rust-cache` v2.9.3, `upload-artifact` v4.6.2, `setup-java` v4.9.1, `setup-gradle` v4.4.3,
  `download-artifact` v4.3.0), each verified by finding the tag that points at the pinned SHA (`git ls-remote --tags`).
  No SHA was changed.

None of this workflow has run on GitHub: it was checked as YAML and every command in it was run locally on macOS only
(see "Not verified here").

### Defects found and fixed

Each has a regression test.

1. **A damaged Arrow page could run the decoder out of memory.** The mutation test: setting byte 1031 of
   `flat-page.arrow` to `0x7F` corrupts a string offset; `VarCharVector.get` then allocated a byte array from that
   value, an `OutOfMemoryError` that the decoder's `catch (Exception)` did not see (it would escape `SidecarClient.page`,
   which catches `RuntimeException`). String offsets are now checked against the data buffer and reported as
   `ArrowDecodeException`, which the client turns into an `io` error. Regression:
   `corrupt_string_offsets_are_rejected_not_an_out_of_memory_error`. Reachable only from a corrupt sidecar reply, not from
   a damaged data file (the sidecar re-encodes pages).
2. **A Parquet `UInt64` above `Long.MAX_VALUE` failed its whole page.** This is the open item left by the sidecar half.
   Confirmed with the real editor before the fix: the grid stayed empty and a banner read "Could not decode page:
   Unsupported UInt64 value 18446744073709551615 in column 'big_u64': exceeds Long.MAX_VALUE" with a Retry button that
   could never succeed (no crash, no IDE exception, so graceful but useless: 500 rows hidden for one value). The decoder
   now returns such a value as `BigInteger`, so the exact number is shown and the sidecar's own order (2^64-1 first when
   descending) is kept. Decision: fix in the plugin, no sidecar change. Tests:
   `uint64_above_long_max_keeps_the_exact_unsigned_value` (replaces the test that pinned the rejection),
   `uint64_above_long_max_reaches_the_model_as_the_exact_number` (real sidecar, sort), and
   `a_uint64_value_above_long_max_shows_in_the_grid_not_an_error` (real editor). The fixture
   `plugin/src/test/resources/u64-above-i64-max.parquet` was written with the `parquet` crate from a scratch program
   (three rows: 1, 2^64-1, null).
3. **The smoke starter, a first version of this task's own code, failed `verifyPlugin`** twice: against every IDE
   because a Kotlin class extending `ModernApplicationStarter` uses `@ApiStatus.Internal` API, and, after switching to
   `ApplicationStarter`, against the first 2026.2 build (`NoSuchMethodError` risk): Kotlin generates a bridge to every
   default method of the interface it was compiled against, and `getShouldReportStatistics` does not exist in
   IU-262.8665.258. The entry point is now a small Java class overriding only the two methods it needs, and the whole smoke command now
   lives in a separate dev-only plugin that is never in the Marketplace zip (`buildPlugin` fails if it is). This is what
   running the oldest build is for.

4. **A slow, load-sensitive existing test.** `SidecarClientTest.cancel_queued_open_reports_cancelled` generated a 2M-row
   file with the debug `gen_fixtures` (unbounded `readAllBytes`/`waitFor`) and opened it twice: 5 to 10 s when idle, 43 s
   busy, 651 s at a load average of 36. It now uses the fake sidecar script with a hold: the opens stay unanswered until
   a release file exists, so the second open is queued deterministically; the `SidecarClientTest` class takes 7 s (was 49 s
   under load). `tasks.test` also has a 20 minute timeout so a stall fails the build.

### Runtime

Apple M4 Pro, JaCoCo attached, 2026-12-11:

- `./gradlew cleanTest test jacocoTestReport jacocoNonUiCoverage buildPlugin`: 114 tests, 48 s in total (machine load
  average about 14 from other builds). Before the tests of this task the 79 tests took 81 s with JaCoCo, mostly the one
  load-sensitive test of defect 4. Per class: `SidecarClientTest` 7 s, `FixtureEditorTest` 7 s, `SidecarLifecycleTest` 5 s.
- `verifyPlugin`, four IDEs: 1 min 44 s with the IDEs cached, 7 min 45 s the first time (downloads).
- `scripts/e2e-smoke.sh`, 14 cases: 81 s (about 6 s each, release sidecar already built).

### Defects found by the filter and export work

Each has a regression test.

1. **NUL in SQL text could run the next cell as SQL (Critical).** The `sqlite3` command line tool cuts a statement at a NUL in a string
   literal, so a text cell holding NUL followed by `'); DROP TABLE x; --` was executed by the importer. Found by the review of the writers with a working
   proof. SQL export now refuses a text value or column name holding NUL with a typed `io` error naming the column and row, and removes the
   partial output.
2. **MySQL and MariaDB backslash breakout (Important).** Standard SQL escaping (quote doubling) is not enough there with the default `sql_mode`.
   Decision: keep standard escaping, start every SQL file with a comment naming the needed `sql_mode`, show the same note in the dialog, no dialect option.
3. **Transposed CSV was O(columns^2 x rows) with an active filter or sort (Important).** Fixed by gathering column windows once.
4. **A nested value cut at the 10,000 display characters gave silently wrong filter answers (Important).** The filter now uses an uncapped
   render of the nested column, in windows of 1,024 rows.
5. **The filter and sort counters in the session tests proved nothing** (a manual counter, no sort counter, cancel during mask rebuild untested).
   The compute helpers now count and the tests assert the counts, including cancel in a mask rebuild.
6. **The "source file" check could be bypassed by a name alias (Important).** On a case-insensitive file system or on Windows, `DATA.PARQUET` named the open
   `data.parquet`. The check now also compares the canonical path of an existing target and the file identity (device and inode, volume and file index).
   A stale temp file or a symlink at the temp name is refused and left alone (`create_new`).
7. **The filter popup accepted `abc` for an Int64 column (Important)**, ending in an error banner with a futile Retry. Numeric and date input are
   checked in the popup first.
8. **Flaky property test `export_prop::csv_and_json_round_trip`** (written in task 6, found in task 7). With a subnormal float (for example `-1.32282361512037e-309`) the
   check `|y - x| <= |x| * 1e-15` cannot hold: serde_json without `float_roundtrip` parses within a couple of ulps, and a subnormal's ulp (4.9e-324) is far larger than 1e-15 of
   its value. The test now checks the emitted text exactly (`"f":{x:?}`, which proves the shortest round-trip form is written) and the parsed value by ulp distance (at most 2, same sign),
   which stays strict for normal values and is exact for subnormals. The failing seed is kept in `tests/export_prop.proptest-regressions`; `PROPTEST_CASES=2000` passes.
9. **Export windows had no byte limit (Important, final review).** The writers read 4,096 rows per window whatever their size; with a filter or
   sort a window is a copy of its rows, and the whole window's text was built before it was written. 400 rows of 1 MB text, filtered, peaked at
   2,250 MB (842 MB for open plus filter). Windows are now sized from the output bytes per row (first window one row, about 4 MiB a window, at most
   4,096 rows) and the text goes to the writer about every 1 MiB, so `export_text` also stops right after its cap. Same run: 860 MB. Regression tests:
   `huge_text_rows_are_exported_one_row_per_window_under_a_filter` (`tests/export.rs`, counts rows per window through `Session::window_stats` and the
   largest single write, in every format) and the ignored `filtered_export_of_big_text_rows_stays_near_the_loaded_size` (`tests/large.rs`). The
   2M-row CSV and JSON exports were re-run: 0.95 s and 1.07 s, peak 304 MB (no slowdown).
10. **A relative output path passed the dialog (Important, final review).** `out.csv` was checked against the IDE's working folder and then refused
   by the sidecar after the dialog had closed. The dialog now refuses a relative path inline and stays open with its options
   (`ExportDialogTest`, "a relative output path is refused").

### Not verified here

- Nothing in `.github/workflows/intellij-bigdata-file-viewer.yml` ran on GitHub Actions: not the Linux and macOS
  `plugin` matrix, `cargo deny` on macOS, the `long-tests` job, the concurrency group or the schedule. The commands were
  run on macOS arm64 locally; the Linux runs of the new Kotlin tests, the smoke script and `ProcessHandle`-based leak
  checks are untested, and `macos-latest` is assumed to be arm64.
- The plugin was never started in PyCharm or the 2026.2 first release; only the verifier ran against them.
- The Avro 5M `load_all` peak RSS note in `large-files.md` was not re-measured and was left as it is.
- Windows: the Kotlin tests and the smoke script were not run there and the CI plugin job does not include it.
