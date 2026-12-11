# Bigdata File Viewer: column filters, header icons and Export Data (design)

Status: draft for approval. Extends the shipped plugin in `intellij/bigdata-file-viewer/`
(see `docs/superpowers/specs/2026-12-11-bigdata-file-viewer-design.md`).

## Intent

The plugin is used to look inside data files from Apache Iceberg and Delta tables (and plain
Parquet/Avro). Looking is not enough: the user wants to narrow the rows to the ones that matter and
take them elsewhere. The reference is the Database tool window's table viewer: a funnel and a sort
arrow on every column header, and an Export Data dialog with an extractor dropdown and a live preview.

Three additions, delivered in two phases:

1. Phase 1: header icons (sort arrow, filter funnel) and per-column filters.
2. Phase 2: Export Data dialog (CSV, JSON, SQL multi-row INSERT, SQL one INSERT per row).

The plugin stays read-only with respect to the data: export writes a new file the user chooses,
never the source file.

## Goals

- Header shows a sort icon (ascending, descending, none) and a filter funnel (highlighted when a
  filter is active). Existing click-to-cycle sorting keeps working.
- Per-column filter via a popup from the funnel. Filters on several columns combine with AND.
- The status bar says how many rows match: `412 of 2,000,000 rows match`.
- Filtering and sorting compose: filter first, sort the matches. Page fetches index into the
  filtered and sorted view.
- Export Data dialog: extractor (CSV, JSON, SQL multi-row INSERT, SQL multiple INSERT statements),
  options (Transpose, Add column header, Add row header, table name for SQL), output file chooser, a
  preview of the first 10 rows, Copy to Clipboard, Export to File, progress and cancel.
- Export covers the current view (active filter and sort), limited to the loaded rows, and the dialog
  says exactly how many rows that is and offers Load all first when the file is capped.

## Non-goals

- Filters pushed into the file scan (seeing rows beyond the loaded rows without Load all). Possible
  later; not now.
- Regex or free-form expression filters, filters on nested sub-fields, saved filters, a query language.
- Editing, adding or removing rows, import, saving back to Parquet/Avro, other export formats
  (Parquet, Excel).
- Exporting from several files at once.

## Anti-goals (a failure even if it works)

- A filter or export that silently covers only part of the file without saying so. When
  `loaded < rows`, the status bar and the export dialog state it.
- Export or filter that freezes the IDE, loads the result into IDE memory, or cannot be cancelled.
- Any write outside the file the user picked in the dialog.

## Approaches considered (picked: filter A, export A)

Filter scope:
- A. Over the loaded rows only (picked): the sidecar filters its in-memory rows the way it sorts them.
  Fast, cancellable, consistent with the existing "sorted over first N of M rows" notice.
- B. Pushed into the scan: sees every row of a multi-million-row file, needs full scans and
  statistics-based pruning. Deferred.

Export writer:
- A. The sidecar writes the file (picked): streams from its rows, progress and cancel through the
  existing protocol, no export data passes through IDE memory, formats are written and tested in Rust.
- B. The plugin writes the file from fetched pages: simpler, but slow and heavy for large exports.

## Design

### Protocol additions (sidecar, JSON commands, J reply frames as today)

- `filter` `{id, filters: [{column, op, value?, value2?, ignore_case?}]}`: replaces the active filter
  set; an empty list clears it. Reply `{ok, matched, loaded}`. Cancellable through `cancel`.
- Filter semantics: rows pass if every filter matches. Operators by column type:
  text and text-rendered types: contains, equals, starts with, ends with, not contains, is null,
  is not null (case-insensitive toggle); integers and floats: =, !=, <, <=, >, >=, between, is null,
  is not null; booleans: is true, is false, is null, is not null. Decimal, date and timestamp
  comparisons use the typed values the Session keeps (the grid renders only a window at a time).
  Nested columns (struct, list, map) filter on their rendered text. NaN never matches comparisons.
- The view the pager sees is `filter then sort`. `page` and `sort` act on the filtered view. `load_all`
  extends the loaded rows and re-applies the active filter and sort to them. The open/sort notice
  keeps its text; the status bar adds the match count.
- `export` `{id, format: csv|json|sql_multi|sql_single, path, options, overwrite}`: writes the current
  view to `path`. Options: `header` (CSV column names row), `row_header` (CSV row-number column),
  `transpose` (CSV only; disabled for the other formats), `table_name` (SQL), `rows_per_statement`
  (SQL multi, default 1000). Progress: `{id, progress: rows_written}` J frames at a bounded rate,
  then a final `{ok, rows_written, bytes}`. The writer streams, writes to a temp file next to the
  target and renames on success, deletes the partial file on cancel or error, refuses to overwrite
  unless `overwrite` is true (the plugin asks the user), and refuses symlinks and non-regular targets.
- `export_text` `{id, format, options, max_rows | max_bytes}`: same writers, to a string. Used for the
  preview (first 10 rows) and Copy to Clipboard (capped at a documented size, e.g. 8 MiB; larger
  exports are directed to Export to File).
- Format rules: CSV follows RFC 4180 quoting, comma delimiter, `\n` line ends, nulls empty. JSON is an
  array of objects with typed values (ints and floats as numbers, booleans, nulls); other types as the
  rendered string; non-finite floats as strings. SQL quotes identifiers with double quotes and strings
  with `''` escaping, writes NULL, TRUE/FALSE and numbers raw; the builder documents decisions for
  non-finite floats, binary (hex literal) and nested values (rendered text as a string). Table name
  defaults to the file name stem sanitised to `[A-Za-z0-9_]`.

### Plugin

- Header renderer: component showing text, a sort icon and a filter icon from the platform's public
  `AllIcons` (builder verifies names exist in 262 without internal or experimental API). Clicking the
  funnel opens a JBPopup with an operator combo and value field(s) for that column's type, Apply and
  Clear. Clicking elsewhere on the header cycles the sort as today. All file-derived text stays
  plain-text (`html.disable`, visible escapes).
- A banner shows active filters ("2 filters active, Clear all") using the existing banner mechanism.
  Filter application is a cancellable background task like sort; failure reverts the filter and
  shows the error banner.
- `PagedTableModel` gains a filter state next to sort state; a generation bump on filter change drops
  stale pages (as it does for sort); row count comes from the filter reply.
- Export Data dialog (`DialogWrapper`): extractor combo, option checkboxes (transpose enabled only for
  CSV), table-name field for SQL, output file chooser, preview pane (read-only editor or text area,
  monospace, refreshed on option change through `export_text` off the EDT, debounced),
  Copy to Clipboard, Export to File with a progress indicator and Cancel. Exposed from a toolbar
  button on the status bar and from the context menu. Dialog text shows `Exporting N rows (filtered)
  of M in the file` and a Load all link when capped.
- Sidecar failures map to the existing `ErrorKind` set; export adds no new wire error kinds (a
  refused overwrite or a non-writable path is `io` with a readable message).

## Constraints (inherited)

- Kotlin and Rust only, no I/O on the EDT, `Disposable` ownership, errors never thrown into the IDE.
- Existing memory budgets stay (512 MiB open, 1 GiB Load all, 64 MiB pages). Filter and export must
  not create copies of the data larger than a small multiple of one page.
- The sidecar was documented as "only opens the file for reading". It now also creates one file chosen
  by the user. `docs/security.md` and the README claim change accordingly and the security review
  covers the export path (temp file, rename, symlinks, overwrite, path traversal through the options).
- No AI attribution in commits.

## Testing

- Sidecar: property test of filter + sort against a reference model (nulls, NaN, duplicates, all
  operators), golden-file tests for each export format and option, CSV and JSON round trips parsed
  back and compared, SQL validated by executing it in SQLite if a dev-only dependency is acceptable
  (otherwise a strict tokeniser test), cancel mid-export leaves no file, overwrite refusal,
  symlink refusal, disk-full or read-only directory error, large export (2M rows) within time and
  memory budgets, hostile cell contents (quotes, newlines, `</script>`, NUL, very long strings,
  invalid UTF-16 sequences).
- Plugin: model tests for filter state and stale-page dropping, header renderer and popup tests,
  Export dialog tests in the sandbox IDE (preview content, options enabling, copy, file export,
  cancel, overwrite prompt), HTML-injection test extended to the new header and dialog, smoke script
  extended with one filter and one export per format.
- Both: fixtures matrix over every fixture; docs and `CHANGELOG` updated; `verifyPlugin` stays
  Compatible without experimental or internal API.

## Left to the builder

Operator labels and popup layout, debounce interval, exact Clipboard cap, SQL dialect details beyond
the rules above, icon names, whether `export_text` and `export` share one writer trait (they should).

## Calls made while checking the design against the code (builder check)

Settled from the code or as minor calls; the author can override any of them.

- Filter values travel as JSON strings and are parsed in the sidecar by column type (int64 above 2^53
  must not pass through a double). Timestamps are ISO-8601, a value without a zone is read as UTC.
  Null and NaN never match any comparison, `!=` included. Columns are addressed by name as `sort` does;
  duplicate names are ambiguous and documented. The sidecar validates operator against type and replies
  `io` with a readable message.
- View model: keep the existing sort permutation; the view is the match mask applied to it (4 bytes per
  row: 8 MB at 2M rows, 40 MB at 10M). A filter change is O(N) with no re-sort and a sort change does not
  re-filter. `page`, `info` and `load_all` use the view length. `load_all` rebuilds mask and view
  before committing and reports `matched`. Filtering evaluates in chunks (about 64k rows) and polls the
  cancel flag between them; sort stays non-cancellable as documented. Filtering a nested column renders
  it in windows.
- Progress: the sidecar needs a progress sink passed into `handle`, and `SidecarClient` a per-request
  callback; the client already tolerates extra J frames except between a page's J and A frame. Progress
  reply keys stay disjoint from `offset` + `rows`.
- Preview: `export_text` is sent as a non-long request, superseded by cancelling the previous request id
  (the client gets an API that returns the id; the handler checks the cancel flag on entry and per row).
  A running export blocks previews and page fetches, so export runs as a background task with the
  editor marked busy and sort, filter and preview disabled meanwhile.
- Counts: status text says what the total is ("412 of 2,000,000 loaded rows match"). After Load all the
  dialog recomputes (the Load all link disables Export until the reply). The sort notice becomes
  "filtered and sorted over first N of M". Reload drops sort and filters.
- Export fidelity: the export writers read the typed data with full values and never use the display
  renderer (which truncates cells and escapes). Decimals, dates and timestamps are written in the same
  text format as the grid; nested values use an uncapped render; binary is `0x` hex. JSON writes int64 as
  a number and decimals as strings. SQL uses `DATE '...'`/`TIMESTAMP '...'` or plain string literals.
- Transpose and row header are CSV only (disabled for other formats). Under transpose the header option
  means a first column of names and the row header a first row of numbers; the preview shows 10 source
  rows as 10 value columns; transposed output streams column by column.
- Export target safety: the sidecar refuses to write onto the open source file (canonical path or
  device and inode equal, which covers hardlinks). The temp file has a recognisable name next to the
  target; the plugin removes it after the process exits; `docs/security.md` lists the leftover after a
  hard kill. After a successful export the plugin refreshes the VFS for the target.
- Clipboard uses a plain `StringSelection` (no HTML flavour). The preview is a read-only `JBTextArea`
  showing escaped text, labelled as such, not an editor component; Copy and Export write exact bytes.
- Docs to change: README and CLAUDE.md "read-only" wording, `docs/security.md` ("does not write, create
  or delete files", the threat-table row, test hooks and limitations), and the `plugin.xml` description.
- UI plumbing: there is no toolbar or context menu today; the status bar gets an Export action link and
  the grid a popup-menu entry; the header needs a custom renderer and the funnel hit-test must run
  before the existing click-to-sort handler.

## Decisions by the author

1. CSV formula injection: a dialog checkbox "Neutralise spreadsheet formulas" (CSV only), on by default.
   When on, a cell starting with `=`, `+`, `-`, `@`, tab or CR is prefixed with `'`. When off, the data is
   written exactly as it is. The preview reflects the checkbox. Negative numbers in numeric columns are
   not prefixed (only text cells are).
2. SQL validation in tests: a strict tokeniser test, plus an optional CI step that pipes the generated
   SQL into the `sqlite3` command line tool. No SQLite crate.
