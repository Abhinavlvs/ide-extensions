# Bigdata File Viewer (IntelliJ)

An IntelliJ Platform plugin that opens Apache Parquet and Apache Avro files as a
sortable, filterable table inside the IDE and can export the shown rows as CSV, JSON or SQL.
The plugin never modifies the source file; it writes only the file you export to, at a path you choose
([security notes](docs/security.md)). A small Rust program (the sidecar) reads the file; the plugin only draws the grid.

Target: IntelliJ IDEA 2026.2 and later (build 262+). The plugin depends only on
`com.intellij.modules.platform`.

## What you see

Double-click a `.parquet` or `.avro` file in the project tree. It opens in an
editor tab named after the file:

- A grid with one column per field and one row per record. Column headers show
  the field names. Numbers are right-aligned, everything else left-aligned.
  A null value shows as a dimmed `null`; a cell whose page is still loading
  shows a dimmed `…`.
- A status bar at the bottom: file path, row count, column count and format
  (Parquet or Avro). When the file has more rows than were loaded it reads
  `N rows loaded of M` and a `Load all` link appears next to it.
- Above the grid, a banner when something needs attention: the file changed on
  disk (with a `Reload` button), the file was deleted, or a page or sort failed
  (with a `Retry` button).
- A funnel icon in every column header opens the filter popup of that column. A filtered grid shows the banner
  `N filters active` with a `Clear all` button, and the status bar reads, for example, `412 of 2,000,000 loaded rows match`.
- An `Export...` link in the status bar (and `Export Data...` in the grid's context menu) opens the Export Data dialog.
- While opening, sorting, filtering, exporting or loading all rows, a cancellable background task
  shows in the IDE status bar. Cancelling leaves the previous state in place.
- If the file cannot be read, a centered error view with a title, the message
  from the sidecar and a `Retry` button (see [Errors](#errors)).

## Install

The plugin is distributed as a zip. Build it (see [Build, test, run](#build-test-run)),
then in the IDE choose Settings, Plugins, the gear icon, Install Plugin from
Disk, and pick `plugin/build/distributions/Bigdata File Viewer-0.1.0.zip`.
Restart the IDE when asked.

A local `./gradlew buildPlugin` bundles the sidecar for the machine you build on
only. The CI workflow builds the sidecar for macOS arm64 and x64, Linux x64 and
arm64, and Windows x64 and assembles a zip with all five. The full developer
install guide is [docs/install-from-disk.md](docs/install-from-disk.md). Signing and
notarizing the bundled macOS binary is a release-time step that is not part of
this repository yet.

## Usage

- Open a file: double-click it. The first 2,000,000 rows are loaded.
- Sort: click a column header. Each click cycles ascending, descending, off for
  the same column; clicking another column starts ascending there.
- Scroll: pages of 500 rows are fetched from the sidecar as you scroll.
- Load all: when the file has more rows than were loaded, click `Load all` in
  the status bar. It loads up to 10,000,000 rows and re-applies the current sort.
- Filter: click the funnel in a column header. The popup offers the operators that fit the column type and
  `Apply` and `Clear`. Clicking elsewhere on the header still sorts.
  - Text: contains, does not contain, equals, not equal, starts with, ends with, is null, is not null (a case option applies to the text operators).
  - Number, date and timestamp: equals, not equal, less than, less or equal, greater than, greater or equal, between, is null, is not null.
    Values are checked in the popup and parsed by the sidecar by column type (int64 values above 2^53 stay exact);
    a timestamp without a zone is read as UTC.
  - Boolean: is true, is false, is null, is not null.
  - Filters on several columns combine with AND. Null and NaN never match a comparison, `not equal` included.
    Struct, list and map columns are filtered on their displayed text. Filters cover the loaded rows only; sorting keeps
    working on the filtered view, and `Load all` re-applies both. Reload drops the sort and the filters.
- Export: click `Export...` in the status bar or choose `Export Data...` in the context menu. The dialog says
  `Exporting N rows (filtered) of M in the file`: the export covers the current view (filter, then sort) of the loaded rows,
  and when the file is capped it says so and offers `Load all` first.
  - Formats: `CSV`, `JSON`, `SQL: multi-row INSERT`, `SQL: one INSERT per row`. CSV uses RFC 4180 quoting, comma, `\n` line ends and
    empty nulls. JSON is an array of objects with typed values (non-finite floats as strings). SQL quotes identifiers with double quotes
    and strings with `''`, and writes `DATE '...'` and `TIMESTAMP '...'` literals. SQLite and SQL Server do not accept these standard SQL
    date and timestamp literals. SQL timestamps are written as the instant in UTC, cut to microseconds, without the zone (nanoseconds
    and the original offset are lost); CSV and JSON write the grid text, which keeps every nanosecond and the offset.
  - Options: `Transpose`, `Add column header` and `Add row header` (CSV only), `Neutralise spreadsheet formulas` (CSV, on by default:
    a text cell that starts with `=`, `+`, `-`, `@`, tab or CR gets a leading `'`; only the first character is checked, and turning it off writes
    the data exactly as it is), a table name and rows per statement (SQL).
  - A preview of the first 10 rows (control characters shown as `{U+XXXX}` escapes; the file gets the exact text), `Copy to Clipboard`
    (plain text; disabled with `Too large to copy (the text is cut at 16 MiB): use Export to File.` for bigger output) and `Export to File`.
  - SQL exports are standard SQL (ANSI quoting) and start with a comment saying so. MySQL and MariaDB need `sql_mode`
    `ANSI_QUOTES,NO_BACKSLASH_ESCAPES` to read them. A text value containing a NUL character cannot be written to SQL and stops
    the export with an error.
  - The output file must be a full (absolute) path; the dialog refuses a relative one and stays open.
  - The file is written next to its final name and renamed on success. An existing file is replaced only after you confirm
    (`The file already exists ... Overwrite it?`); the opened source file, symlinks and non-regular files are refused. The result is a balloon:
    `Exported N rows to <path>`, `Export cancelled, no file was written` or `Export failed: <reason>`; a Reload or closing the tab during the
    export gives `Export stopped, no file was written`, and an export that ended without any reply gives `Export did not complete; check whether
    the file was written`. Cancelling or failing leaves no file.
    The exported file gets mode 0600 on Unix.
- Cancel: use the cancel button of the background task in the IDE status bar.
- Copy: select cells and use the usual copy shortcut (copies the cell values).
- The grid shows the first 300 characters of a cell, ending in `…` when cut; the
  tooltip shows the first 2,000. The sidecar itself cuts cells at 10,000 characters.

## Supported formats and codecs

| Format | Extension | Compression codecs |
|--------|-----------|--------------------|
| Parquet | `.parquet` | uncompressed, snappy, gzip, zstd |
| Avro | `.avro` | null, deflate, snappy |

Any other codec (for example lz4 or brotli in Parquet) fails with the
typed error `unsupported_codec` and an error view that suggests re-saving the
file with zstd, snappy or no compression. Extensions are matched case-insensitively.

## Supported types and how they display

The sidecar converts both formats to Arrow. Booleans, integers, floats and
strings stay typed. Everything else is shown as text:

| Type | Display |
|------|---------|
| Decimal | plain decimal text, scale kept (`12.50`) |
| Date | `2024-01-31` |
| Time, timestamp | Arrow's ISO-style text (`2024-01-01T00:00:00.123Z`; timestamps with a UTC zone end in `Z`) |
| Binary, fixed | hex with a `0x` prefix (`0xdeadbeef`) |
| Struct, record, list, array, map | compact JSON-like text (`{"city":"Paris","zip":75001}`) |
| Avro enum, UUID | the string |
| Avro union of null and one type | that type, nullable |
| Any other Avro union, recursive Avro types | JSON-like text |
| Null | a dimmed `null` (real null, not the text "null") |

Fixtures that cover these are in [`fixtures/`](fixtures) (`flat`, `nullable`,
`nested`, `logical`, `empty`, plus broken files for the error cases).

## Filtering and export notes

- A filter runs in the sidecar over the loaded rows in chunks of 65,536 rows and polls the cancel flag between chunks.
  The filtered view costs 4 bytes per matching row (the row indices of the view) plus 1 bit per loaded row for the
  match mask: at most 8 MB at 2M rows and 40 MB at 10M, no copy of the data. A sort adds its own 4 bytes per loaded row.
- Export writes the typed full values, not the grid's cut and escaped text. It streams to disk in windows of at most 4,096 rows,
  sized from the bytes per row so a file of huge cells is written a few rows at a time (the CSV transpose writes column by column and is slow on very wide files). Copy and the preview use `export_text`,
  capped at 16 MiB.
- Duplicate column names are ambiguous for filters (the first column of that name is used) and give duplicate keys in the JSON
  export and an invalid column list in SQL.
- JSON writes int64 as a JSON number: JavaScript consumers lose precision above 2^53. A CSV cell with a NUL character is written raw.

## Sorting

- Nulls come last, in both ascending and descending order.
- The sort is stable: rows that compare equal keep their original order.
- Numbers, decimals, dates and timestamps sort by value. Floats follow the IEEE
  total order: negative infinity, numbers, positive infinity, NaN.
- Struct, list, map and union columns sort by their displayed text.
- The sort covers the loaded rows only. On a capped file the status bar shows
  `sorted over first N of M rows`.

## Limits

Details, measurements and how to reproduce them are in
[docs/large-files.md](docs/large-files.md). In short:

- `open` loads at most 2,000,000 rows. The status bar shows the total.
- Sorting works on the loaded rows. Rows past the cap are neither shown nor sorted.
- `Load all` reads up to 10,000,000 rows. A larger file stays capped.
- Loading stops at 2,000,000 rows or 512 MiB of decoded data (10,000,000 rows / 1 GiB after Load all), whichever comes first. A decompression bomb inside one Parquet page, and a file with tiny rows followed by huge rows, are not bounded ([docs/security.md](docs/security.md)).
  On the measured 7-column test file the sidecar
  uses about 310 MB after `open` and about 1.4 to 1.6 GB after `Load all` on
  10M rows. The sidecar's memory is outside the IDE heap.
- Sort and the Avro row-count scan cannot be cancelled once started. Filter and export can.
- Filters and export cover the loaded rows only; there is no filter pushed into the file scan.

## Errors

The sidecar reports a typed error and the plugin shows a matching view.

| Kind | Title | Meaning |
|------|-------|---------|
| `corrupt` | Corrupt file | the file is damaged or not valid Parquet/Avro |
| `unsupported_codec` | Unsupported compression codec | the file uses a codec this build does not include |
| `empty` | Empty file | the file has no rows |
| `io` | I/O error | the file cannot be read, has an unsupported extension, or the sidecar process died |
| `cancelled` | Cancelled | you cancelled the task; the previous state is kept |

A failed page or sort shows a banner with `Retry` and keeps what was already loaded.

## Privacy

Files are read locally. The only file the plugin writes is the export you ask for. The plugin makes no network connections of its own, and
text that comes from a file (cells, column names, tooltips, paths, error messages)
is always drawn as plain text, never as HTML, so a file cannot make the IDE fetch a
URL (covered by `HtmlInjectionTest`). The IDE itself, and a file that lives on a
network drive, are outside this statement. The sidecar has no network
code: neither `Cargo.toml` nor `Cargo.lock` lists an HTTP, TLS or async-runtime
crate, and the sources use no socket API (checked with a search for `reqwest`,
`hyper`, `ureq`, `tokio`, `openssl`, `rustls`, `std::net`, `TcpStream` and
`UdpSocket`). The plugin talks to the sidecar over the child process's
stdin and stdout only.

## Architecture

```
IDE (Kotlin plugin)                         sidecar (Rust, bdfv-sidecar)
  BigDataEditor, GridView, PagedTableModel    protocol.rs   command loop
  SidecarClient  --- stdin: JSON lines --->   session.rs    loaded rows + sort + filter view
                                              filter.rs / export.rs
                 <-- stdout: frames --------  reader.rs     FormatReader trait
                                              parquet_reader.rs / avro_reader.rs
```

- The plugin starts one sidecar process per open editor. `SidecarLocator` finds
  the bundled `bin/<os>-<arch>/bdfv-sidecar[.exe]`, extracts it to the IDE
  system directory and marks it executable.
- Commands are one JSON object per line on stdin: `open`, `page`, `sort`,
  `load_all`, `filter`, `export`, `export_text`, `cancel`, `close`.
- Replies are frames on stdout: a 4-byte big-endian length, a 1-byte kind and
  the payload. Kind `J` is a JSON reply; kind `A` is an Arrow IPC stream holding
  the requested page (`ArrowFrameDecoder` reads it with Apache Arrow Java).
  Logs go to stderr.
- The sidecar keeps the loaded rows as Arrow arrays and answers page requests;
  the IDE keeps at most 20 pages of 500 rows.
- One request runs at a time. `cancel` bypasses the queue and sets a flag that
  readers check between chunks.

## Repository layout

```
intellij/bigdata-file-viewer/
  plugin/    Kotlin plugin, Gradle build (build.gradle.kts, src/main, src/test)
  sidecar/   Rust crate bdfv-sidecar (src/, tests/, rust-toolchain.toml)
  fixtures/  small Parquet and Avro files used by both test suites
  scripts/   gen-third-party.sh (licence notices and texts), e2e-smoke.sh (headless smoke: open, filter and export), check-sql-with-sqlite.sh (CI: loads exported SQL into sqlite3), gradle-licenses.init.gradle
  docs/      large-files.md (limits and measurements), security.md (threat model, limits, controls),
             testing.md (suites, numbers), review-backlog.md (open review findings),
             install-from-disk.md (build and install the zip)
  THIRD_PARTY_NOTICES.md, THIRD_PARTY_LICENSES.txt   generated list and licence texts; shipped in the plugin zip with LICENSE
  CHANGELOG.md, CLAUDE.md
```

Regenerate the third-party files after a dependency change with `scripts/gen-third-party.sh`
(needs cargo, a JDK and network on a first run; it fails if a bundled crate or jar has no licence text).
`./gradlew buildPlugin` fails if the zip lacks `LICENSE`, `THIRD_PARTY_NOTICES.md` or `THIRD_PARTY_LICENSES.txt`.

CI is defined in
[`.github/workflows/intellij-bigdata-file-viewer.yml`](../../.github/workflows/intellij-bigdata-file-viewer.yml).

## Build, test, run

Prerequisites: JDK 21 and a Rust toolchain from [rustup](https://rustup.rs). The
sidecar pins its toolchain in `sidecar/rust-toolchain.toml` (rustup installs it
on first use; the minimum supported version is Rust 1.88).

Sidecar, from `sidecar/`:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release          # target/release/bdfv-sidecar
```

Plugin, from `plugin/`:

```sh
./gradlew spotlessCheck        # ktlint (spotlessApply fixes)
./gradlew test                 # builds a debug sidecar first, then runs the unit tests
./gradlew runIde               # sandbox IDE with the plugin and the host's sidecar
./gradlew buildPlugin          # zip in build/distributions, host platform only
./gradlew verifyPluginProjectConfiguration
```

`./gradlew test` and `buildPlugin` run `cargo` themselves and fail with a clear
message if it is not on `PATH` or in `~/.cargo/bin`.

Bundling all five platforms (what CI does): put the prebuilt binaries under
`<dir>/bin/<os>-<arch>/` (`macos-arm64`, `macos-x64`, `linux-x64`,
`linux-arm64`, `windows-x64`; `bdfv-sidecar.exe` on Windows, executable bit set
on the others) and run:

```sh
./gradlew buildPlugin -PsidecarBinariesDir=<dir>
```

The build then skips cargo and fails in `verifySidecarBundle` if a platform
binary is missing, empty, or not executable. Without the property only the
build host's platform is bundled and the build says so.

The opt-in large-file checks are described in [docs/large-files.md](docs/large-files.md).

### Behind a TLS-intercepting proxy

If Gradle cannot download dependencies because a corporate proxy re-signs TLS
traffic, give the Gradle JVM a truststore that contains the proxy's root
certificate, for example:

```sh
export GRADLE_OPTS="-Djavax.net.ssl.trustStore=/path/to/truststore.jks -Djavax.net.ssl.trustStorePassword=<password>"
```

For cargo, set `CARGO_HTTP_CAINFO` to a PEM bundle with the same root
certificate. Keep truststores and proxy settings out of the repository.

## How to add a new format

1. Write a reader in `sidecar/src/<format>_reader.rs` that implements the
   `FormatReader` trait from `sidecar/src/reader.rs`: `format_name`, `schema`,
   `row_count` (and `scan_row_count` if the count is not known up front) and
   `read_range`, which returns rows `[offset, offset + limit)` as one Arrow
   `RecordBatch` and checks the `cancel` flag between row groups or batches,
   returning `ViewerError::Cancelled` when it is set. Model it on
   `ParquetReader::open` in `parquet_reader.rs` or `AvroReader::open` in
   `avro_reader.rs`. Use the variants of `ViewerError` in `error.rs`
   (`Corrupt`, `UnsupportedCodec`, `Empty`, `Io`, `Cancelled`) so the plugin
   shows the right error view.
2. Declare the module in `sidecar/src/lib.rs` and add an extension arm to
   `open_reader` in `reader.rs`.
3. Add the extension in the plugin. The extension list exists in three places that must agree: a `FileType`
   object next to `AvroFileType.kt` and `ParquetFileType.kt`, a matching `<fileType>` element in
   `plugin/src/main/resources/META-INF/plugin.xml`, and `SUPPORTED_EXTENSIONS` in `BigDataEditorProvider.kt`.
   Add a label for the format in `StatusBarPanel.formatName`.
4. Add fixtures to `write_fixtures` in `sidecar/src/bin/gen_fixtures.rs`, run
   `cargo run --bin gen_fixtures -- ../fixtures` (never with `--help`: it writes files), and commit only the new
   files.
5. Register every new fixture in the lists that fail on an unknown fixture, otherwise the build is red:
   - `READABLE` and `ALL` in `sidecar/src/testsupport.rs`, and the row-count entry in `sidecar/tests/fixtures.rs`;
   - `FixtureMatrixTest.kt` (the `readable` list expands only `.parquet` and `.avro`, so a new extension needs
     the expansion extended; the test `every_fixture_in_the_directory_is_covered_by_this_matrix` fails
     otherwise) and the `readable` and `failing` lists in `FixtureEditorTest.kt`;
   - `cases` in `scripts/e2e-smoke.sh` (`<rows> <columns>`, or `error:<kind>`); the script fails on a fixture
     without an expectation.
6. Add tests: reader tests in `sidecar/tests/` (see `parquet_reader.rs`, `avro_reader.rs`) and the extension
   cases in `plugin/src/test/kotlin/.../FileTypeTest.kt`.
7. Update the text the user sees: the codec hint in `ErrorPanel.hintFor` (it names the Avro codecs, add the new
   format's), the codec lists in the `plugin.xml` description and in this README, and `CHANGELOG.md`.
8. Run `./gradlew spotlessCheck test verifyPlugin` and `scripts/e2e-smoke.sh`.

## Known gaps

- The editor UI was not verified in a real window: the sandbox IDE had no
  display here. Scrolling feel, header-click sorting and the `Load all` and
  Cancel controls were exercised through `SidecarClient` and `PagedTableModel`
  in tests, not by hand.
- Peak memory was measured on macOS only. The Linux measurement code exists but
  was not run; Windows is not measured.
- Loading stops at 2,000,000 rows or 512 MiB of decoded data (10,000,000 rows / 1 GiB after Load all), whichever comes first. A decompression bomb inside one Parquet page, and a file with tiny rows followed by huge rows, are not bounded ([docs/security.md](docs/security.md)).
- The Windows file-identity check that refuses to export onto the open file (a hardlink to it) is compiled in a scratch
  crate only and is not verified by CI (see [docs/security.md](docs/security.md)).
- Only the macOS arm64 sidecar has been built and run locally. The other four
  platforms are built by the CI workflow, which has not been run yet; the macOS
  x64 binary is cross-compiled on an arm64 runner.
