# Bigdata File Viewer: column filters, header icons and Export Data Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add per-column filters, sort and filter icons in the grid header, and an Export Data dialog (CSV, JSON, SQL multi-row INSERT, SQL one INSERT per row) to the shipped plugin.

**Architecture:** The Rust sidecar gains a filter engine (a match mask applied over the existing sort permutation, giving one "view") and streaming export writers, both reached through new JSON commands (`filter`, `export`, `export_text`) with progress frames. The Kotlin plugin gains filter state in `PagedTableModel`, a header renderer with icons and a filter popup, and an Export dialog backed by `SidecarClient`.

**Tech Stack:** Rust (arrow-rs, existing crates; no new runtime crates), Kotlin, IntelliJ Platform (`DialogWrapper`, `JBPopup`, `Task.Backgroundable`), JUnit3-style `BasePlatformTestCase`, proptest.

**Spec:** `docs/superpowers/specs/2026-12-11-bigdata-filter-export-design.md` (read it first; it records the decisions and the builder-check calls). Existing design: `docs/superpowers/specs/2026-12-11-bigdata-file-viewer-design.md`. Everything lives under `intellij/bigdata-file-viewer/`.

## Global Constraints

- Work on `main` as new commits on top of the existing history; never amend or rewrite. No AI attribution in any commit message. Do not push.
- No new runtime crates or Gradle libraries without `cargo deny check` staying clean; no SQLite crate (spec decision 2).
- No I/O or blocking on the EDT; every `Disposable` registered with a parent; errors never thrown into the IDE (typed `ErrorKind`, no new wire kinds).
- Memory budgets unchanged: 512 MiB open, 1 GiB after Load all, 64 MiB page frames, 256 MiB plugin frame cap. A filter view costs 4 bytes per row; export must not buffer the result.
- All file-derived text shown in Swing stays plain text (`html.disable`, `visibleEscapes`); the export preview is a read-only `JBTextArea` of escaped text, not an editor component.
- Only public, non-experimental IntelliJ APIs: `./gradlew verifyPlugin` (already fails on internal or experimental usage) must stay Compatible on all four IDEs.
- Sidecar gates after every sidecar task: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo deny check`. Plugin gates: `./gradlew spotlessCheck test` (spotlessApply for formatting).
- The sidecar's JSON commands stay strict (unknown or malformed fields are typed `io` protocol errors).

## Review Focus (inputs the spec implies and no task's happy path exercises)

1. A filter on a capped file (`loaded < rows`): counts and notices must say "loaded rows", never imply the whole file.
2. Null and NaN: never match any comparison (including `!=`); `is null` matches nulls only; filter plus sort keeps nulls last.
3. Export onto the file that is open (same canonical path, hardlink, symlink to it) must be refused; an existing target needs `overwrite`.
4. Hostile cell contents in every export format: quotes, newlines, NUL, `=`/`+`/`-`/`@` leading cells, very long strings, lone surrogates, binary: output must parse back (CSV, JSON) or tokenise (SQL) to the same values; the display renderer's 10,000-character cut must never appear in an export.
5. Cancel or kill during export: no partial target file; the recognisable temp file is removed (sidecar on cancel/error, plugin after process exit).

---

### Task 1: Sidecar filter engine

**Files:**
- Create: `sidecar/src/filter.rs`, `sidecar/tests/filter.rs`, `sidecar/tests/filter_prop.rs`
- Modify: `sidecar/src/lib.rs` (module), `sidecar/src/error.rs` only if a helper is needed

**Interfaces:**
- Produces:
  - `pub enum Op { Contains, NotContains, Equals, NotEquals, StartsWith, EndsWith, Lt, Le, Gt, Ge, Between, IsNull, NotNull, IsTrue, IsFalse }` with `Op::from_wire(&str) -> Option<Op>` (wire names are the lowercase snake_case of the variant names).
  - `pub struct Filter { pub column: String, pub op: Op, pub value: Option<String>, pub value2: Option<String>, pub ignore_case: bool }`
  - `pub fn evaluate(data: &RecordBatch, filters: &[Filter], cancel: &AtomicBool) -> Result<BooleanArray, ViewerError>`: AND over filters, evaluated in chunks of 65,536 rows with a cancel poll between chunks (`ViewerError::Cancelled`); a filter whose column does not exist, whose operator does not suit the column type, or whose value does not parse for the column type is `ViewerError::Io` with a readable message naming column, operator and type.

- [ ] **Step 1: Write failing tests** in `sidecar/tests/filter.rs`: table-driven over `fixtures/types.parquet` and `fixtures/types.avro` covering every operator on at least one column of each type (string, int32, int64, float, double with NaN and inf, boolean, decimal, date, timestamp with and without zone, bytes, struct/list/map rendered text, all-null column); asserts null and NaN never match any comparison including `NotEquals`; `Between` is inclusive; case-insensitive toggle for text operators; a timestamp without zone is parsed as UTC; int64 values above 2^53 compare exactly (values arrive as strings); wrong operator for type, unknown column and unparseable value return `Io` with a message containing the column name; an empty filter list matches every row; cancelling mid-evaluation returns `Cancelled`.
- [ ] **Step 2: Run** `cargo test --test filter` and see it fail (module missing).
- [ ] **Step 3: Implement** `filter.rs`: parse each `value`/`value2` once per filter by the column's Arrow type, evaluate per chunk with Arrow compute kernels where they exist (string `contains`/`starts_with`/`ends_with` via `arrow::compute::kernels::comparison`, numeric and temporal comparisons on typed arrays) and a typed loop otherwise; nested columns filter on their rendered text, rendering in windows (never the whole column at once). Decimal compares by scale-aware integer comparison.
- [ ] **Step 4: Add `filter_prop.rs`**: proptest of `evaluate` against a plain reference model (Rust `Option<i64>`/`f64`/`String` vectors, same operators) with random null patterns, duplicates and NaN, single and combined filters.
- [ ] **Step 5: Run all sidecar gates**; expect pass.
- [ ] **Step 6: Commit** `feat(sidecar): column filter engine` and `test(sidecar): filter table and property tests`.

### Task 2: Session view (filter then sort)

**Files:**
- Modify: `sidecar/src/session.rs`, `sidecar/src/sort.rs` only if the permutation API needs a small accessor, `sidecar/tests/session.rs`
- Test: `sidecar/tests/session.rs` (extend), `sidecar/tests/matrix.rs` (extend)

**Interfaces:**
- Consumes: `filter::{Filter, evaluate}`, existing `Session::sort`, `sorted_indices`.
- Produces:
  - `Session::filter(&mut self, filters: &[Filter], cancel: &AtomicBool) -> Result<u64, ViewerError>` (returns matched count; empty list clears the filter; state is unchanged on error or cancel).
  - `OpenInfo` gains `pub matched: u64` (equals `loaded` when no filter is active).
  - `try_page`, `info`, `sort` and `load_all` operate on the view = the full sort permutation (or identity) restricted by the match mask; `try_page` offsets and the clamp use the view length, not `data.num_rows()`.
  - `load_all` rebuilds the mask and view before committing (state unchanged on error), and the active filter and sort survive it.

- [ ] **Step 1: Write failing tests**: filter then page returns exactly the matching rows in file order; filter plus sort returns matches sorted with nulls last in both directions and stable ties; clearing the filter restores the full view; `matched` in `info`; a filter followed by `load_all` extends the loaded rows and applies the filter to them; sort change does not re-evaluate the mask (assert via a test counter hook or by timing-free call counting on an internal method); an error or cancel leaves the previous view untouched; offsets past the view end return an empty page.
- [ ] **Step 2: Run, see failures. Step 3: Implement** the view as `view: Option<UInt32Array>` (matching row indices, in sort order when a sort is active) rebuilt by filtering the existing permutation with the mask; a filter change is O(N) with no re-sort; a sort change recomputes the permutation and re-applies the existing mask.
- [ ] **Step 4: Run sidecar gates**; Commit `feat(sidecar): filtered and sorted session view`.

### Task 3: Protocol `filter` command and client API

**Files:**
- Modify: `sidecar/src/protocol.rs`; `plugin/src/main/kotlin/dev/idextensions/bigdatafileviewer/{PageSource,SidecarClient}.kt`
- Test: `sidecar/tests/protocol.rs`, `sidecar/tests/server.rs`, `plugin/src/test/kotlin/.../SidecarClientTest.kt`, `PagedTableModelTest.kt` fake `PageSource`

**Interfaces:**
- Wire: `{"id":N,"cmd":"filter","filters":[{"column":"c","op":"contains","value":"x","value2":null,"ignore_case":false}]}` replies `{"id":N,"ok":true,"matched":412,"loaded":2000000}`. Cancellable via the existing `cancel`. Malformed filter objects, unknown ops or missing required values are `io` protocol errors. Filter values are always JSON strings (or absent).
- Kotlin: `enum class FilterOp(val wire: String)` (same variants as `Op`), `data class ColumnFilter(val column: String, val op: FilterOp, val value: String? = null, val value2: String? = null, val ignoreCase: Boolean = false)`, `data class FilterResult(val matched: Long, val loaded: Long)`, `PageSource.filter(filters: List<ColumnFilter>): FilterResult`, `SidecarClient.filter(...)` implementing it (a normal, cancellable request; cancellation of the coroutine sends `cancel`). `LoadResult` and the `open` reply parse gain `matched`.

- [ ] **Step 1: Write failing tests** (sidecar server test: filter then page over stdio; cancel during a filter on a large generated batch; strict-parse rejections; Kotlin `SidecarClientTest` against the real debug sidecar: filter then page values, clear, error mapping to `ErrorKind.IO`, coroutine cancel sends cancel).
- [ ] **Step 2-4: Implement and run** both suites' gates. Commit `feat: filter command in the sidecar protocol and client`.

### Task 4: Filter state in the model, status text and banner

**Files:**
- Modify: `plugin/.../PagedTableModel.kt`, `StatusBarPanel.kt`, `BigDataEditor.kt` (ViewState wiring only), `EditorTasks.kt`
- Create: `plugin/.../FilterState.kt`
- Test: `PagedTableModelTest.kt`, `StatusBarPanelTest.kt`, `BigDataEditorTest.kt` (extend), `FilterStateTest.kt`

**Interfaces:**
- Produces: `internal data class FilterState(val filters: Map<Int, ColumnFilter> = emptyMap())` with `fun with(column: Int, f: ColumnFilter?): FilterState`, `val active: Boolean`, `fun toWire(columnNames: List<String>): List<ColumnFilter>`; `PagedTableModel.applyFilter(state: FilterState, onDone: (ViewerException?) -> Unit)` (generation bump drops stale pages exactly as `applySort` does; row count comes from the reply's `matched`; `getRowCount` reads a mutable matched count); `StatusBarPanel` text `412 of 2,000,000 loaded rows match` (thousands separators as the existing formatter, `Locale.US`); sort notice becomes `filtered and sorted over first N of M rows` when both are active; a filter banner `N filters active` with a Clear all action using the existing banner mechanism; Reload drops sort and filters; a failed filter reverts to the previous state with the error banner and Retry; the filter runs as a cancellable background task like sort and marks the editor busy.

- [ ] **Step 1: Write failing tests**: model drops stale pages on filter change; failed filter reverts; Clear all restores row count; status text and notice strings for filter-only, sort-only, both, capped and uncapped files; Reload resets; the busy flag blocks sort and filter while a filter runs.
- [ ] **Step 2-4: Implement, run `./gradlew spotlessApply test`**. Commit `feat(plugin): filter state, match counts and filter banner`.

### Task 5: Header icons and filter popup

**Files:**
- Create: `plugin/.../FilterPopup.kt`, `plugin/.../HeaderIcons.kt` if icons need a small wrapper
- Modify: `plugin/.../GridView.kt` (header renderer and hit-testing), `BigDataEditor.kt`
- Test: `GridViewHeaderTest.kt` (new), `HtmlInjectionTest.kt` (extend), `FixtureEditorTest.kt` (extend)

**Interfaces:**
- Consumes: `FilterState`, `ColumnFilter`, `PagedTableModel.applyFilter`, `SortState`.
- Produces: header renderer showing the (visible-escaped, `html.disable`) column name, a sort icon (up, down, or neutral) and a filter funnel (highlighted when that column has an active filter), icons from public `AllIcons.General` (`ArrowUp`, `ArrowDown`, `Filter`; the implementer verifies the names exist in build 262 and falls back to another public icon, never internal API); hit-testing: a click on the funnel rectangle opens `FilterPopup` and does not sort; a click anywhere else on the header keeps cycling the sort exactly as today (resizing the column keeps working: hit-test uses the header's current column rectangle). `FilterPopup(column: ColumnInfo, current: ColumnFilter?, onApply: (ColumnFilter?) -> Unit)` built with `JBPopupFactory.createComponentPopupBuilder`: operator combo limited to the operators valid for the column's Arrow type (text, numeric, boolean, nested-as-text; decimals, dates and timestamps offer the comparison operators and `Between`), value field(s) shown only when the operator needs them, an Ignore case checkbox for text operators, Apply, Clear, Enter applies, Escape cancels.

- [ ] **Step 1: Write failing tests**: header click geometry (funnel vs sort), operator list per type (a table test over every fixture column type), popup Apply produces the expected `ColumnFilter`, Clear removes it, funnel highlight state, header and popup never interpret `<html>` (extend the existing local-server sensor test with a hostile column name and filter value), the real editor on `flat.parquet` filters and shows fewer rows and the new status text.
- [ ] **Step 2-4: Implement, run `./gradlew spotlessApply test verifyPlugin`**. Commit `feat(plugin): sort and filter icons in the header and a filter popup`.

### Task 6: Sidecar export writers

**Files:**
- Create: `sidecar/src/export.rs`, `sidecar/tests/export.rs`, `sidecar/tests/export_prop.rs`
- Modify: `sidecar/src/lib.rs`

**Interfaces:**
- Consumes: `Session` view (Task 2).
- Produces:
  - `pub enum Format { Csv, Json, SqlMulti, SqlSingle }` with `from_wire` (`csv`, `json`, `sql_multi`, `sql_single`).
  - `pub struct ExportOptions { pub header: bool, pub row_header: bool, pub transpose: bool, pub neutralise_formulas: bool, pub table_name: String, pub rows_per_statement: usize }` with validation: `transpose` and `row_header` are only valid for `Csv`; `rows_per_statement` in 1..=100,000 (default 1,000); `table_name` sanitised to `[A-Za-z0-9_]`, non-empty, not starting with a digit.
  - `pub fn write_export(session: &Session, format: Format, opts: &ExportOptions, out: &mut dyn Write, max_rows: Option<usize>, progress: &mut dyn FnMut(u64), cancel: &AtomicBool) -> Result<u64, ViewerError>` returns rows written; reads the typed data of the view in windows of at most 4,096 rows, never the display renderer (no 10,000-character cut, no ellipsis).
  - Value rules: CSV per RFC 4180 (comma, `\n`, quote fields containing comma, quote, CR or LF; nulls empty; with `neutralise_formulas` a text cell starting with `=`, `+`, `-`, `@`, tab or CR is prefixed `'`, numeric columns never are); JSON array of objects, ints and floats as numbers, booleans, nulls, decimals as strings, non-finite floats as strings, other types as their grid text, nested values as text, `NaN`/`inf` never emitted as bare tokens; SQL identifiers double-quoted, strings single-quoted with `''`, `NULL`, `TRUE`/`FALSE`, numbers raw, non-finite floats `NULL`, binary `X'hex'`, dates `DATE 'YYYY-MM-DD'`, timestamps `TIMESTAMP 'YYYY-MM-DD HH:MM:SS[.ffffff]'` (UTC), decimals raw numeric literals; `SqlMulti` batches `rows_per_statement` rows per `INSERT INTO t (cols) VALUES (...),(...);` and `SqlSingle` writes one statement per row. Transpose (CSV): one output line per column; with `header` the first field is the column name, with `row_header` the first line is the row numbers; streams column by column.

- [ ] **Step 1: Write failing golden tests** per format, option and fixture (`flat`, `nullable`, `nested`, `logical`, `types` in both file formats): exact expected bytes for small cases checked in as `tests/data/export/*.txt`; round-trip tests that parse the CSV (a small RFC 4180 reader written in the test) and JSON (`serde_json` is already a dependency) back and compare to the typed values; a strict SQL tokeniser test (quotes closed, statements end with `;`, balanced parentheses, value count equals column count per row); hostile-content tests (quotes, CR, LF, NUL, leading `=`/`+`/`-`/`@`, 10,000-plus-character cells proving no truncation, lone-surrogate-like and emoji text, binary); formula neutralisation on/off; transpose with header/row_header combinations; `max_rows`; cancellation mid-write returns `Cancelled`; progress callback monotonic.
- [ ] **Step 2: Add `export_prop.rs`**: proptest generating random batches (nulls, strings with quotes and newlines, floats with NaN/inf), writing CSV and JSON and parsing back equal.
- [ ] **Step 3-4: Implement and run sidecar gates**. Commit `feat(sidecar): export writers for CSV, JSON and SQL` and tests.

### Task 7: Protocol `export` and `export_text`, progress frames and file safety

**Files:**
- Modify: `sidecar/src/protocol.rs`, `sidecar/src/export.rs` (file target helper), `plugin/.../SidecarClient.kt`, `PageSource.kt`
- Create: `sidecar/tests/export_files.rs`
- Test: `sidecar/tests/server.rs`, `SidecarClientTest.kt`

**Interfaces:**
- Wire: `{"id","cmd":"export","format","path","options":{...},"overwrite":false}` replies `{"id","ok":true,"rows_written":N,"bytes":B}` after zero or more progress frames `{"id","progress":rows_written}` (a bounded rate, at most about 10 per second; key `progress`, disjoint from `offset`/`rows`). `{"id","cmd":"export_text","format","options","max_rows":10,"max_bytes":N}` replies `{"id","ok":true,"text":"...","truncated":bool}`; the preview uses `max_rows` 10, Copy to Clipboard uses `max_rows` unset and `max_bytes` 8 MiB (reply `truncated: true` and the dialog says so and points to Export to File). Both are cancellable; `export_text` is sent as a non-long request. The handler checks the cancel flag on entry and per window. `handle()` receives a progress sink; `Inner::send` is reachable only through it.
- File safety (`export`): write to `<dir>/.bdfv-export-<pid>-<id>.tmp` in the target directory (created with mode 0600, `create_new`), `fsync`, then rename to the target; refuse if the target exists and `overwrite` is false (`io`: "file already exists"); refuse if the target resolves (canonical path, or device and inode for existing files, covering hardlinks) to the open source file; refuse a target that is a symlink or not a regular file; refuse a missing or non-directory parent; delete the temp file on error or cancel; never follow a symlink for the temp file.
- Kotlin: `data class ExportOptions(...)`, `enum class ExportFormat(val wire: String)`, `data class ExportResult(val rows: Long, val bytes: Long)`, `SidecarClient.export(format, options, path, overwrite, onProgress: (Long) -> Unit, onStart: (Int) -> Unit): ExportResult` and `SidecarClient.exportText(format, options, maxRows: Int?, maxBytes: Int?, onStart: (Int) -> Unit): ExportText(text, truncated)`; per-request progress callbacks stored on `Pending`; `onStart` hands back the request id so the dialog can cancel a superseded preview.

- [ ] **Step 1: Write failing tests**: sidecar over stdio: export of each format to a temp dir produces the expected file and progress frames end with the final reply; overwrite refusal and acceptance; refusal onto the open source file by the same path, a hardlink, and a symlink pointing at it; refusal of a symlink target, a directory target and a missing parent; cancel mid-export leaves no target and no temp file; a read-only directory gives a readable `io` error; `export_text` truncation flag; a second `export_text` can supersede a first by cancelling it (the first returns `cancelled`); Kotlin client tests with the real sidecar for progress callbacks, cancel, and error mapping; the reader keeps the page J-then-A pairing intact when a progress frame arrives for another request (a regression test with a fake sidecar).
- [ ] **Step 2-4: Implement and run both gates.** Commit `feat: export and export_text commands with progress, safe file writing` (sidecar and client).

### Task 8: Export Data dialog

**Files:**
- Create: `plugin/.../ExportDialog.kt`, `plugin/.../ExportTask.kt`
- Modify: `plugin/.../StatusBarPanel.kt` (Export link), `GridView.kt`/`BigDataEditor.kt` (grid popup-menu entry `Export Data...`), `PagedTableModel.kt` only if a read accessor is needed
- Test: `ExportDialogTest.kt`, `StatusBarPanelTest.kt` (extend), `HtmlInjectionTest.kt` (extend)

**Interfaces:**
- Consumes: `SidecarClient.export/exportText`, `FilterState`, `SortState`, `OpenInfo.matched`.
- Produces: `ExportDialog(project, client, info, defaultFileName)` as a `DialogWrapper`: extractor combo (CSV, JSON, SQL multi-row INSERT, SQL one INSERT per row), checkboxes Transpose, Add column header, Add row header (enabled only for CSV), Neutralise spreadsheet formulas (CSV only, on by default), Table name and Rows per statement (SQL only), Output file field with a save chooser (`FileChooserFactory.createSaveFileDialog`, default `<file stem>.csv|json|sql` next to the source), a read-only escaped `JBTextArea` preview of the first 10 rows labelled as escaped, refreshed on any option change through `exportText` off the EDT with a 300 ms debounce and cancel of the superseded request, a heading `Exporting N rows (filtered) of M in the file` and, when the file is capped, a Load all link that disables Export until the `load_all` reply, then recomputes the counts and says so if the budget stopped the load; buttons Copy to Clipboard (plain `StringSelection`, shows a note when `truncated`), Export to File and Cancel. Export to File runs as a `Task.Backgroundable` with progress and Cancel (cancel sends `cancel`), marks the editor busy (sort, filter and preview disabled meanwhile), asks before overwriting an existing file and passes `overwrite`, refreshes the VFS for the target on success, shows a balloon `Exported N rows to <path>` and a readable error otherwise. After a process exit during export the plugin deletes any `.bdfv-export-*.tmp` it can identify next to the target. The status bar gets an `Export...` action link; the grid gets a popup-menu entry.

- [ ] **Step 1: Write failing tests** (sandbox IDE, real sidecar): the dialog opens for each fixture, option enabling per format, preview text equals the sidecar's `export_text` for each format and updates when options change, hostile column names and values never render as HTML and appear escaped in the preview, Export to File writes the exact expected bytes for `flat.parquet` as CSV, JSON and both SQL forms, overwrite prompt and refusal onto the source file shows the error, cancel mid-export leaves no file, Copy to Clipboard puts the plain text on the clipboard, a capped file shows the Load all link and counts recompute, the filtered and sorted view is what gets exported.
- [ ] **Step 2-4: Implement; run `./gradlew spotlessApply test verifyPlugin`**. Commit `feat(plugin): Export Data dialog`.

### Task 9: End-to-end checks, documentation and security notes

**Files:**
- Modify: `scripts/e2e-smoke.sh`, `.github/workflows/intellij-bigdata-file-viewer.yml` (sqlite3 step), `README.md`, `CLAUDE.md`, `CHANGELOG.md`, `docs/security.md`, `docs/testing.md`, `docs/review-backlog.md`, `plugin.xml` description and change-notes
- Test: `sidecar/tests/large.rs` (ignored tests), smoke script

- [ ] **Step 1: Smoke script**: one filter and one export per format against a fixture in the headless IDE, asserting the log and the output files; the script's unknown-fixture guard stays.
- [ ] **Step 2: Large tests (ignored, run in the long-tests job)**: a 2M-row filter plus sort within a time and memory budget recorded in `docs/testing.md`; a 2M-row CSV and JSON export streamed to disk with RSS within the budget and cancel returning promptly with no leftover files; a SQL export of the wide-row file.
- [ ] **Step 3: CI**: an optional step that pipes the generated `.sql` outputs into the `sqlite3` command line tool when it is present on the runner (skipped, not failed, otherwise).
- [ ] **Step 4: Documentation**: replace the "read-only" claims accurately (README, CLAUDE.md, plugin.xml description: the plugin never modifies source files and only writes the file you export to); `docs/security.md`: export write path (temp file, rename, symlink and source-file refusal, overwrite rule, leftover temp after a hard kill), the formula-neutralisation default and its limits, the new commands and limits table rows, filter cost (view bytes per row); README usage for filters and export with the exact status texts and formats; CHANGELOG under `[Unreleased]`; testing.md numbers and defects found; backlog entries for deferred work (filter pushdown into the scan, regex filters, export to Parquet, nested sub-field filters).
- [ ] **Step 5: Final gates**: all sidecar gates, `./gradlew spotlessCheck test buildPlugin verifyPlugin`, `scripts/e2e-smoke.sh`, relative-link check over new Markdown, `git grep -n '/Users/'` clean.
- [ ] **Step 6: Commit** `docs: filters and Export Data` (and `test:` / `ci:` pieces as appropriate).
