# Changelog

All notable changes to this plugin are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- The plugin no longer claims to be read-only: it never modifies the source file and writes only the file you export to,
  at a path you choose. The export is written to a temp file next to the target (created new, mode 0600) and renamed; an
  existing target is replaced only after you confirm, and the open source file, symlinks and non-regular files are refused.
  A cancelled or failed export leaves no file. See `docs/security.md` for the limits (rename race, file mode 0600,
  Windows file identity not verified by CI).
- Export Data (status bar link or grid context menu): writes the filtered and sorted loaded rows as CSV, JSON or SQL (multi-row or
  one INSERT per row) to a file, or copies the text, with a live escaped preview of the first 10 rows, CSV options (transpose, headers,
  formula neutralising) and a cancellable background export.
- A filter funnel in every column header opens a popup with the operators that fit the column type (text, number,
  boolean, date and timestamp). Filters on several columns combine with AND, the funnel is highlighted on filtered
  columns, and clicking elsewhere on the header still sorts.
- Parquet files compressed with ZSTD (the Apache Iceberg default, also written by Spark, DuckDB and Polars) open
  instead of failing with "Unsupported compression codec". Parquet codecs are now uncompressed, Snappy, GZIP and ZSTD.
- A Parquet page that declares more than 256 MiB uncompressed is refused as a corrupt file before it is decoded.

### Fixed

- Export no longer needs memory in proportion to 4,096 rows: windows are sized from the bytes per row and the text is
  written about every 1 MiB, so a filtered export of 400 rows of 1 MB text peaks at about the loaded size (860 MB instead
  of 2.25 GB). Copy (`export_text`) stops right after its 16 MiB cap.
- The Export dialog refuses a relative output path instead of closing and failing in the sidecar.
- A Copy reply that arrives after an option change is dropped instead of setting the clipboard or the "too large" state.
- A Reload or close during an export now says `Export stopped, no file was written`; an export without any outcome says
  `Export did not complete; check whether the file was written` instead of claiming it was cancelled.
- Docs and the dialog's SQL note say that SQLite and SQL Server reject `DATE '...'`/`TIMESTAMP '...'` literals and that SQL
  timestamps are UTC microseconds without the zone.

## [0.1.0] - 2026-12-11

### Added

- Open `.parquet` and `.avro` files in a table inside the IDE (the file is never changed).
- Click a column header to sort (ascending, descending, off). Nulls sort last
  and the sort is stable.
- Pages of 500 rows are fetched on demand from a bundled Rust sidecar; the first
  2,000,000 rows are loaded and `Load all` raises that to 10,000,000.
- Parquet codecs: uncompressed, Snappy, GZIP. Avro codecs: null, deflate, Snappy.
- Typed error views (corrupt file, unsupported codec, empty file, I/O error) with
  a Retry button, and a banner when the file changes or disappears on disk.
- Cancellable background tasks for open, sort and load all.
- Sidecar binaries for macOS arm64 and x64, Linux x64 and arm64, Windows x64.
- Loading is capped in bytes as well as rows: 512 MiB of decoded data at open and 1 GiB after `Load all`. When the byte
  budget stops loading first, the file shows as capped; after a `Load all` that is still capped the link is hidden.
- Pages are bounded: an oversized page fails only that page with a typed error, and the client keeps working.
- Text from a file (cells, column names, tooltips, paths, messages) is shown as plain text, never as HTML, so a file
  cannot make the IDE fetch a URL. Bidi, zero-width and other invisible characters are shown as `{U+XXXX}` escapes.
- Hostile files fail closed: schema nesting limit, checked Parquet footers and Avro block counts, bounded Avro schema
  expansion, strict protocol arguments; a depth bomb gives a typed corrupt error instead of a crash.
- The grid shows the rows the sidecar actually loaded, with a notice when a file declares a different total.
- A Parquet `UInt64` value above 9,223,372,036,854,775,807 shows as the exact unsigned number, and a damaged page with
  corrupt string offsets is reported as an I/O error instead of running the IDE out of memory.
- Sidecar stderr (for example the reason of a reader panic) is logged to `idea.log`, capped at 200 lines.
- LICENSE, third-party notices and all third-party licence texts are included in the plugin zip.

[Unreleased]: https://github.com/Abhinavlvs/ide-extensions/compare/intellij-v0.1.0...HEAD
[0.1.0]: https://github.com/Abhinavlvs/ide-extensions/releases/tag/intellij-v0.1.0
