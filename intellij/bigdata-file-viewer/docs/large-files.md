# Large files

How the viewer behaves on files with millions of rows, what was measured, and
how to reproduce it.

## Behavior

- **The sidecar holds the rows, the IDE does not.** The Rust sidecar reads the
  file and keeps the loaded rows as typed Arrow arrays. The plugin asks for
  pages of 500 rows (`PagedTableModel.PAGE_SIZE`) and keeps at most 20 pages
  (`MAX_CACHED_PAGES`). Scrolling to an unloaded page fetches it; the grid shows
  empty cells until it arrives.
- **Row and byte cap.** `open` loads at most `DEFAULT_CAP_ROWS = 2_000_000`
  rows and at most 512 MiB of decoded data, whichever comes first. Rows are read
  in chunks of up to 8192 rows; the chunk size shrinks for large rows (see
  [testing.md](testing.md), "Limits"). The total row count is reported
  separately, so the UI can tell that the file has more rows than are loaded.
  The environment variable `BDFV_CAP_ROWS` overrides the row cap (a test hook
  that the shipped binary also reads).
- **Sort works on the loaded rows only.** The sidecar sorts a permutation of the
  loaded rows (stable, nulls last in both directions). On a capped file the grid
  shows the notice `sorted over first N of M rows` (or `sorted over first N rows`
  when the total is unknown). Rows beyond the cap are not part of the sort.
- **Load all.** `load_all` reads further rows until `LOAD_ALL_BUDGET_ROWS =
  10_000_000` rows are loaded, the loaded data reaches 1 GiB, or the file ends, then re-applies the current sort.
  A file with more than 10M rows stays capped after Load all; the notice then
  reads `sorted over first 10,000,000 of M rows`. If `load_all` fails or is
  cancelled the session keeps the rows and sort it had before.
- **Cancel.** Every request has a cancel flag. It is checked between 8192-row
  chunks and between Parquet row groups and batches, and for every record when
  Avro skips or decodes. A cancelled `open` or `load_all` returns the error kind
  `cancelled` and leaves the previous state. Things that are not cancellable:
  the sort itself (one Arrow kernel call, tens to hundreds of ms at 2M rows; a
  cancel sent during a sort lets it finish and the reply is `ok`), and the Avro
  block-header scan that counts rows (see below). Cancelling from the plugin
  releases the caller immediately; the sidecar finishes or aborts in the
  background and later requests queue behind it.
- **Filter.** `filter` evaluates the filters over the loaded rows in chunks of 65,536 rows and polls the cancel flag between
  chunks, so a filter can be cancelled and then keeps the previous view. The view needs 4 bytes per matching row plus 1 bit per loaded row for the
  match mask (a sort adds 4 bytes per loaded row); at 2M rows that is at most 8 MB per structure, about 40 MB at 10M. Measured (2M rows): a text filter 39 ms, a
  numeric range 9 ms, a sort of the 1M filtered rows 160 ms, peak RSS 339 MB ([testing.md](testing.md), "Large files").
  Rows past the cap are not filtered. Filtering a struct, list or map column renders it as text in windows of 1,024 rows.
- **Export.** `export` streams the filtered, sorted loaded rows to disk in windows of at most 4,096 rows sized to about 4 MiB of output
  (one row at first, then from the bytes per row), writing about every 1 MiB, so memory does not grow with the output or the cell size:
  2M rows as CSV (190 MB) or JSON (294 MB) take 1.3 s and 1.9 s (0.95 s and 1.07 s after the window sizing) with the sidecar at about 304 MB RSS before and after;
  400 filtered rows of 1 MB text add under 20 MB to the 842 MB of open plus filter. A 500-column, 100,000-row SQL export takes 4 to 5 s.
  A cancel is answered in a few milliseconds and leaves no file. The export covers the loaded rows only: use `Load all` first for more.
- **Process model.** One request runs at a time per sidecar, in arrival order.
  `cancel` bypasses the queue.

### Parquet vs Avro

| | Parquet | Avro |
|---|---|---|
| Total rows | from the footer, free | counted by scanning block headers at `open` (seeks over block data) |
| Reading a range | decodes only the row groups that overlap it | decodes records sequentially from a cursor |
| Loading at the cap | linear | linear (the cursor continues where the last chunk ended; it restarts from the file start only for a range behind the cursor) |
| Cancel granularity | per row group and batch | per record |

The row count scan for Avro does not check the cancel flag. It reads one block
header per block (a block is about 16 KB of data by default) and seeks past the
data, so it costs about 20 ms for a 36 MB, 2M-row file on a warm cache. I did not
add a cancel check: the `FormatReader::scan_row_count` signature has no cancel
parameter, and changing it touches every reader and test for a step that is
short on local files. On a slow or network file system it may take longer and
cannot be interrupted. Avro files with very large blocks are cheaper to scan,
not costlier.

### Wide rows and huge cells

- Cells longer than `MAX_CELL_CHARS = 10_000` characters are cut when a page is
  rendered and end in `…`. The full value stays in sidecar memory. A page whose
  payload would pass 64 MiB (many wide columns) gets a lower cap for that page,
  down to 8 characters, with the same `…` mark; it still has every requested
  row.
- Loading is capped in bytes as well as rows (512 MiB at `open`, 1 GiB after
  `load_all`), so very wide rows or very large cells give a capped file with
  fewer rows loaded, and the "sorted over first N of M rows" notice. RSS while
  loading is about 2 to 2.5 times the bytes held (measured 2.27 GB for 1.08 GB held). The
  budget is passed by at most one chunk when rows look alike, but not when small
  rows are followed by huge ones (measured: 800 MiB loaded against a 512 MiB
  budget). The measurements below come from a
  7-column file with short values; a 500-column, 100,000-row file and a file
  with one 64 MB cell were measured later; see [testing.md](testing.md).

## Measurements

Machine: Apple M4 Pro, 48 GB RAM, macOS (Darwin 25.6.0), NVMe SSD, warm file
cache. Release build (`cargo build --release`), rustc 1.100.1. Measured on
2026-12-11. Single runs on an otherwise idle machine; expect run-to-run noise of
10 to 20 percent (more for the RSS of the 10M load).

Test file (`gen_fixtures --large`): 7 columns (`id` Int64 ascending, `name`
string `row-N`, `score` Float64, `ts` timestamp, `maybe` nullable Int32, `rnd`
Int64 scrambled, `tag` 16-char hex string scrambled), Snappy, row groups of
100,000 rows, 10M rows. The Avro file (`--large-avro`) has the same columns,
Snappy codec.

Times are measured at the protocol level (a child sidecar process, from sending
the command to receiving the reply). Peak RSS is the kernel high-water mark of
the sidecar process (see "Reproducing").

| Measurement | Result |
|---|---|
| Parquet 10M rows: `open` at the 2M default cap | 1.3 to 1.7 s |
| Peak RSS after that open and two pages | 306 to 310 MB |
| `page(offset 1,999,900, limit 100)` | 0.1 to 0.4 ms |
| `page(0, 100)` | 0.1 ms |
| Sort 2M rows desc by `id` (already ordered input) | 5 ms |
| Sort by `ts` (already ordered input) | 5 ms |
| Sort by `rnd` (scrambled Int64) | 94 ms |
| Sort by `maybe` (Int32 with nulls) | 163 ms |
| Sort by `name` (string) | 185 ms |
| Sort by `tag` (scrambled string) | 290 to 370 ms |
| Peak RSS during any of those sorts | 336 to 341 MB (about +30 MB over the open) |
| `load_all` to 10M rows (5 runs, fresh sidecar each) | time 5.11 / 5.14 / 5.50 s (min / median / max); peak RSS 1421 / 1424 / 1428 MB |
| `load_all` to 10M with a sort by `name` active (5 runs) | time 5.93 / 6.01 / 6.26 s; peak RSS 1584 / 1585 / 1588 MB |
| Cancel during Parquet `open` (10M cap) | 0.3 to 2 ms to the `cancelled` reply |
| Cancel during `load_all` with a sort active | 0.1 to 1 ms |
| Cancel sent 100 ms into a sort of 2M strings | sort finishes, reply `ok` after 60 ms |
| Avro 1M rows, load at the cap (in-process `Session::open`) | 0.29 to 0.41 s |
| Avro 2M rows, load at the cap | 0.57 to 0.79 s (ratio 2M/1M about 1.9 to 1.95) |
| Avro 5M rows: `open` at the 2M default cap | 0.84 s, current RSS 312 MB |
| Avro 5M rows: `load_all` after the 2M-row open | 1.25 s (1.8 s before the fix in testing.md, defect 4); peak RSS 733 MB was measured before it and not repeated |
| Cancel an Avro `open` of 5M rows (cap 5M) after 500 ms | 1.5 to 64 ms |

Plugin level (`LargeFileTest`, real `SidecarClient` and `PagedTableModel`, 10M-row
Parquet, release sidecar):

| Step | Result |
|---|---|
| `open` | 1.9 s; 2,000,000 loaded of 10,000,000, capped |
| Last loaded row (row 1,999,999) through the model | 65 ms |
| Sort by `tag` desc, notice shown | 315 ms; `sorted over first 2,000,000 of 10,000,000 rows` |
| `loadAll` | 8.2 s; 10,000,000 loaded, not capped |
| Cancel a running sort: caller released | 1 ms (the next request waited about 0.9 s for the sort to end) |
| Cancel a running `open`: caller released | under 1 ms; the following `open` took 1.4 s |
| JVM heap growth over the whole run (after GC) | 0 MB at the MB resolution |

The acceptance budgets are 10 s for `open`, 1 s for a late `page`, and 1.5 GB peak
RSS after `open` at the default cap. They hold with a wide margin (about 1.5 s,
under 1 ms, about 310 MB).

**Memory note for users.** The 1.5 GB budget applies to `open` at the default
cap only. Load all on a 10M-row file of this shape makes the sidecar use about
1.4 GB, and about 1.6 GB when a sort is active. Plan for 1.5 to 1.6 GB of
sidecar memory (outside the IDE heap). The Load all link tooltip says so.

### What changed to get these numbers

- `Session::open` and `load_all` join the chunks column by column, freeing a
  column's source arrays as soon as it is joined. This was meant to lower peak
  memory. Measured A/B on the same file, 5 runs each: `load_all` to 10M without
  a sort peaks at 1425 to 1433 MB before and 1421 to 1428 MB after (no change);
  with a sort active 1608 to 1611 MB before and 1584 to 1588 MB after (about 24
  MB, 1.5 percent). Treat it as no reliable improvement. The earlier figure of
  1.49 GB for the sorted case came from one outlier run and should be
  disregarded. The old 2M rows stay alive until the new data replaces them
  (needed so a failed or cancelled `load_all` leaves the session unchanged), so
  the peak is dominated by the full data plus the sort permutation and the
  transient copy of the last joined column. I found no cheap, safe reduction
  that keeps that guarantee, so none was made.
- Avro loading needed no change. It was unmeasured and might have been
  quadratic, but the reader's cursor already continues where the previous chunk
  ended: 1M rows load in about 0.3 s and 2M in about 0.6 s. A regression test
  guards it.
- Sort at the cap needed no change (the slowest case, 2M scrambled strings, takes
  about 0.3 s and adds about 30 MB), so the stable-sort row-number tiebreak key
  was kept.

## Reproducing

All commands run from `intellij/bigdata-file-viewer/sidecar`. Generated files are
large; set `BDFV_LARGE_DIR` to a scratch directory (default: the system temp
dir). The tests delete their files when they end. Nothing generated is committed.

```sh
cargo build --release

# Acceptance (10M rows: open < 10 s, late page < 1 s, peak RSS < 1.5 GB),
# Avro linear-load guard (open and load_all), Avro cancel check. The heavy tests
# serialize on a lock, so any --test-threads value is safe:
BDFV_LARGE_DIR=/path/to/scratch cargo test --release --test large -- --ignored

# The measurement table above (prints markdown rows; asserts nothing). The two
# report tests only do work when BDFV_MEASURE=1; the acceptance command above
# runs them as no-ops that print "skipped":
BDFV_MEASURE=1 BDFV_LARGE_DIR=/path/to/scratch cargo test --release --test large \
  measure_report -- --ignored --nocapture
# load_all repeated (default 5 runs, BDFV_REPEATS=N to change), min/median/max source:
BDFV_MEASURE=1 BDFV_LARGE_DIR=/path/to/scratch cargo test --release --test large \
  measure_load_all_repeats -- --ignored --nocapture

# Filter and export at scale (2M-row files, the 500-column SQL export). With BDFV_SQL_KEEP_DIR the SQL outputs stay
# for scripts/check-sql-with-sqlite.sh <dir> 100000:
BDFV_LARGE_DIR=/path/to/scratch cargo test --release --test large -- --ignored --nocapture \
  filter_and export_two export_cancel sql_export

# Generate files by hand:
./target/release/gen_fixtures --large /path/big.parquet --rows 10000000
./target/release/gen_fixtures --large-avro /path/big.avro --rows 1000000
```

Peak RSS: the test spawns the sidecar as a child. On macOS it runs under
`/usr/bin/time -l` and reads "maximum resident set size" (bytes) when the child
exits. On Linux it reads `VmHWM` from `/proc/<pid>/status` before closing stdin.
Both are kernel high-water marks, not samples. "Current RSS" in the report is
from `ps -o rss= -p <pid>`. The Linux path was written but not run on this
machine.

Plugin-level check (needs the release sidecar built as above, and the Gradle
setup of the plugin):

```sh
cd ../plugin
./gradlew test --tests '*LargeFileTest*' -Dbdfv.large=true -i
# optional: -Dbdfv.large.file=/path/big.parquet to reuse a 10M-row file
```

Without `-Dbdfv.large=true` Gradle leaves the class out of the run (JUnit 3 style
tests cannot report "skipped", and an early return would show as passed), and
running it directly in an IDE without the flag fails with a message. It prints
the `LARGE` lines quoted above. It also checks that a cancelled `load_all` and a
cancelled `open` really stop (the sidecar answers the next request within
milliseconds, not after the full load), and that a cancelled sort was running
(the next request waited behind it for over 100 ms); a sort itself cannot be
aborted.

The Avro regression test is `avro_load_at_cap_is_linear`: 1M rows must load in
under 20 s and time(2M) / time(1M) must be under 3.

### Generated file sizes and time

Release `gen_fixtures` on the machine above (single runs; the 10M run twice):

| File | Generation time | Size on disk |
|---|---|---|
| `--large` Parquet, 10M rows | 2.5 s | 460 MB |
| `--large-avro` 1M rows | 0.9 s | 43 MB |
| `--large-avro` 2M rows | 1.7 s | 85 MB |
| `--large-avro` 5M rows | 4.4 s | 214 MB |

The tests generate and delete these files, so allow that much free space in
`BDFV_LARGE_DIR` (the acceptance command peaks at about 0.6 GB: the 10M Parquet
file, or the 1M and 2M Avro files, one test at a time).

## Known limits

- Rows past the cap (2M, or 10M after Load all) are not shown and not sorted.
- The caps count rows and decoded bytes (512 MiB at `open`, 1 GiB at `load_all`),
  but the decoder's own transient memory is not bounded: a compression bomb
  inside one Parquet page is inflated whole by the parquet crate. Sorting a
  struct, list, map or union column also builds that column as text, outside
  the byte budget.
- Schemas nest at most 64 levels (Parquet footer: 129 groups), an Avro schema
  expands to at most 100,000 nodes and 128 levels, and an Avro value nests at
  most 128 decode levels (about 40 nodes of a linked list); beyond that the
  file is `corrupt` with a "nesting too deep" or "too large" message.
- Sorting a struct, list, map or union column sorts by its rendered text, which
  materializes that column as text for the sort.
- The sort and the Avro row-count scan cannot be cancelled once started.
- Filter and export need fewer than 2^32 rows as well (the view holds `u32` indices).
- Sort needs fewer than 2^32 rows (always true under the 10M budget).
- Not verified with a real GUI: scrolling feel, header-click sorting and the
  Load all and Cancel buttons in a running IDE. The sandbox IDE has no display
  here, so the same paths were exercised through `SidecarClient` and
  `PagedTableModel` in `LargeFileTest`. Peak RSS on Linux and Windows is not
  measured.
