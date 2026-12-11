# bigdata-file-viewer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An IntelliJ Platform plugin that opens `.avro` and `.parquet` files in a read-only sortable grid, backed by a Rust sidecar that streams Arrow IPC.

**Architecture:** A Kotlin plugin (`FileEditorProvider` + `JBTable` over a paged model) starts a bundled Rust sidecar per open file. Commands go to the sidecar as JSON lines on stdin. Replies come back on stdout as length-prefixed frames: JSON status frames and Arrow IPC record-batch frames. The sidecar loads rows up to a cap, sorts them with Arrow kernels (nulls last) and serves pages.

**Tech Stack:** Kotlin, Gradle with the IntelliJ Platform Gradle Plugin (from the IntelliJ Platform Plugin Template), Arrow Java (`arrow-vector`), Rust (`arrow`, `parquet`, `apache-avro` crates), `cargo`.

**Spec:** `docs/superpowers/specs/2026-12-11-bigdata-file-viewer-design.md`

## Global Constraints

- Layout: `intellij/bigdata-file-viewer/plugin/` (Kotlin/Gradle) and `intellij/bigdata-file-viewer/sidecar/` (Rust), under `intellij/`, next to `zed/`. Everything for this plugin lives inside `intellij/bigdata-file-viewer/`.
- Depend only on the IntelliJ Platform. No `com.intellij.modules.python` dependency.
- Declare the supported IDE build range in the Gradle config (sinceBuild/untilBuild).
- Editor via `FileEditorProvider`. File types registered in `plugin.xml`.
- Grid is `JBTable` with a custom `TableModel`, working in light and dark themes.
- No I/O on the EDT. UI updates via `invokeLater`. `Disposable` kills the sidecar and releases handles on tab close.
- Nulls sort last. Sort cycle: ascending, descending, off.
- Sort memory cap: default 2M rows. Over the cap the UI shows "sorted over first N of M rows".
- Errors are typed: `corrupt`, `unsupported_codec`, `empty`, `io`. They show as a message in the editor and never throw into the IDE.
- Sidecar logs go to stderr only. Stdout carries frames only.
- Read-only. No ORC/CSV/JSON, no remote files, no editing in v1.
- Commit messages carry no AI attribution lines.

## Wire format (referenced by tasks 5, 8 and 9)

- Command (plugin to sidecar, one JSON object per line): `{"id":N,"cmd":"open","path":"..."}`, `{"id":N,"cmd":"page","offset":O,"limit":L}`, `{"id":N,"cmd":"sort","column":"name"|null,"dir":"asc"|"desc"}`, `{"id":N,"cmd":"load_all"}`, `{"id":N,"cmd":"cancel","target":M}`, `{"id":N,"cmd":"close"}`.
- Frame (sidecar to plugin): 4-byte big-endian payload length, 1-byte kind (`J` = UTF-8 JSON, `A` = Arrow IPC stream), then payload.
- Status JSON: `{"id":N,"ok":true,...}` or `{"id":N,"ok":false,"error":{"kind":"corrupt|unsupported_codec|empty|io|cancelled","message":"..."}}`. Progress: `{"id":N,"progress":0.0-1.0}`.
- `open` ok-reply: `{"id","ok":true,"format":"parquet|avro","columns":[{"name","type"}],"rows":N|null,"loaded":N,"capped":bool}`.
- `page` ok-reply: a `J` frame `{"id","ok":true,"offset","rows"}` followed by one `A` frame. Primitive columns (bool, ints, floats, utf8) keep their Arrow type. Every other type (struct, list, map, union, enum, bytes, decimal, date, timestamp) arrives as Utf8 text.

## Review Focus

- Float columns with NaN, +inf, -inf and nulls: sort must be total, with NaN after numbers and nulls last. Test in Task 4.
- Sorting a column of nested type (struct/list/map): it sorts by the rendered text. Test in Task 4.
- Cell with a very large value (a 5 MB string or bytes): the display text is truncated to 10,000 chars with an ellipsis, so the grid stays responsive. Test in Task 3.
- File path containing spaces and non-ASCII characters. Test in Task 5.
- Sidecar killed mid-request, and file deleted or changed while open: the editor shows an error panel with a retry action, with no exception into the IDE. Test in Task 9.

---

### Task 1: Fixtures and generator

**Files:**
- Create: `intellij/bigdata-file-viewer/sidecar/Cargo.toml`, `intellij/bigdata-file-viewer/sidecar/src/bin/gen_fixtures.rs`
- Create (generated, committed): `intellij/bigdata-file-viewer/fixtures/{flat,nested,nullable,logical}.{parquet,avro}`, `intellij/bigdata-file-viewer/fixtures/corrupt.parquet`, `intellij/bigdata-file-viewer/fixtures/empty.parquet`, `intellij/bigdata-file-viewer/fixtures/empty.avro`, `intellij/bigdata-file-viewer/fixtures/unsupported_codec.parquet`

**Interfaces:**
- Produces: `cargo run --bin gen_fixtures -- <outdir>` writes the fixture set. `cargo run --bin gen_fixtures -- --large <path> --rows N` writes a Parquet file with N rows (int, string, double, timestamp, nullable columns, written in row groups of 100k), never fully in memory. Not committed.

- [ ] **Step 1:** Add the crate with `bin` target. Write a test `fixtures_have_expected_shape` that runs the generator into a temp dir and asserts each file exists and `flat.parquet` is under 20 KB.
- [ ] **Step 2:** Run `cargo test fixtures_have_expected_shape`. Expected: FAIL (no generator).
- [ ] **Step 3:** Implement the generator. Fixture content: `flat` has int, long, double, bool, string. `nested` has struct, list of struct, map, union (Avro), enum (Avro). `nullable` has nulls in every column plus an all-null column. `logical` has decimal, date, timestamp-millis, timestamp-micros, bytes. `corrupt` is a valid file with the footer truncated. `unsupported_codec` is a Parquet file with a codec the reader is built without (builder picks one; document which).
- [ ] **Step 4:** Run the test. Expected: PASS. Run the generator to commit the fixtures.
- [ ] **Step 5:** Commit: `feat(sidecar): fixture generator and committed fixtures`.

### Task 2: Reader trait and Parquet reader

**Files:**
- Create: `intellij/bigdata-file-viewer/sidecar/src/error.rs`, `intellij/bigdata-file-viewer/sidecar/src/reader.rs`, `intellij/bigdata-file-viewer/sidecar/src/parquet_reader.rs`
- Test: `intellij/bigdata-file-viewer/sidecar/tests/parquet_reader.rs`

**Interfaces:**
- Produces (`error.rs`): `enum ViewerError { Corrupt(String), UnsupportedCodec(String), Empty, Io(String), Cancelled }` with `fn kind(&self) -> &'static str` returning the wire kind.
- Produces (`reader.rs`): `trait FormatReader: Send { fn format_name(&self) -> &'static str; fn schema(&self) -> SchemaRef; fn row_count(&self) -> Option<u64>; fn read_range(&mut self, offset: u64, limit: usize, cancel: &AtomicBool) -> Result<RecordBatch, ViewerError>; }` and `fn open_reader(path: &Path) -> Result<Box<dyn FormatReader>, ViewerError>`, which picks the reader by extension.

- [ ] **Step 1:** Write failing tests: `flat_parquet_schema_and_count` (5 columns, row count from footer), `read_range_returns_requested_window`, `corrupt_parquet_is_corrupt_error`, `empty_parquet_is_empty_error`, `unsupported_codec_is_unsupported_error`, `cancel_flag_returns_cancelled`.
- [ ] **Step 2:** `cargo test --test parquet_reader`. Expected: FAIL.
- [ ] **Step 3:** Implement `ParquetReader` over `parquet::arrow` using a local file, reading by row group so `read_range` only decodes the groups it needs. Map parquet errors to `ViewerError` by kind.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(sidecar): FormatReader trait and Parquet reader`.

### Task 3: Avro reader and value rendering

**Files:**
- Create: `intellij/bigdata-file-viewer/sidecar/src/avro_reader.rs`, `intellij/bigdata-file-viewer/sidecar/src/render.rs`
- Test: `intellij/bigdata-file-viewer/sidecar/tests/avro_reader.rs`, `intellij/bigdata-file-viewer/sidecar/tests/render.rs`

**Interfaces:**
- Consumes: `FormatReader`, `ViewerError` (Task 2).
- Produces (`render.rs`): `fn render_for_display(batch: &RecordBatch) -> RecordBatch` keeps bool/int/float/utf8 columns typed and converts all other types to Utf8 JSON-like text. `const MAX_CELL_CHARS: usize = 10_000`: longer text is cut and ends with `…`.
- Produces (`avro_reader.rs`): `AvroReader` implementing `FormatReader`. `row_count()` returns `None` until `scan_row_count(&mut self)` has run. That function sums block record counts from block headers without decoding.

- [ ] **Step 1:** Write failing tests: `avro_flat_schema_and_rows`, `avro_nested_enum_union_render_as_text`, `avro_row_count_from_block_headers`, `empty_avro_is_empty_error`, `render_decimal_date_timestamp_bytes` (assert exact strings, for example decimal `12.50`, date `2024-01-31`, timestamp ISO-8601 UTC, bytes as `0x`-prefixed hex), `render_truncates_5mb_cell_to_10000_chars`.
- [ ] **Step 2:** Run `cargo test`. Expected: FAIL.
- [ ] **Step 3:** Implement. Convert Avro records to Arrow via `apache-avro` plus the Arrow builders (or the `arrow-avro` crate if present at build time, builder's choice). Render with Arrow's display utilities where they give the readable form, custom code only for bytes and truncation.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(sidecar): Avro reader and display rendering`.

### Task 4: Session and sorting

**Files:**
- Create: `intellij/bigdata-file-viewer/sidecar/src/session.rs`, `intellij/bigdata-file-viewer/sidecar/src/sort.rs`
- Test: `intellij/bigdata-file-viewer/sidecar/tests/sort.rs`, `intellij/bigdata-file-viewer/sidecar/tests/session.rs`

**Interfaces:**
- Consumes: `open_reader`, `render_for_display`.
- Produces (`session.rs`): `struct Session` with `fn open(path: &Path, cap_rows: usize, cancel: &AtomicBool) -> Result<Session, ViewerError>`, `fn info(&self) -> OpenInfo { format, columns: Vec<(String, String)>, rows: Option<u64>, loaded: usize, capped: bool }`, `fn sort(&mut self, col: Option<(&str, Dir)>) -> Result<(), ViewerError>`, `fn page(&self, offset: usize, limit: usize) -> RecordBatch` (already rendered), `fn load_all(&mut self, budget_rows: usize, cancel: &AtomicBool) -> Result<(), ViewerError>`.
- Produces (`sort.rs`): `enum Dir { Asc, Desc }`, `fn sorted_indices(batch: &RecordBatch, column: &str, dir: Dir) -> Result<UInt32Array, ViewerError>`. Nulls always last in both directions. Nested columns sort by their rendered text.

- [ ] **Step 1:** Write failing tests: `sort_ints_asc_desc_nulls_last`, `sort_strings`, `sort_bool`, `sort_timestamps`, `sort_floats_nan_inf_null_total_order` (order asc: -inf, numbers, +inf, NaN, null), `sort_nested_column_by_rendered_text`, `sort_none_restores_file_order`, `cap_limits_loaded_rows_and_sets_capped` (cap 3 on a 10-row fixture), `load_all_raises_cap_up_to_budget`.
- [ ] **Step 2:** `cargo test --test sort --test session`. Expected: FAIL.
- [ ] **Step 3:** Implement. Sorting runs on the typed batch, and rendering happens per page afterwards so ordering is on real values (decimals and timestamps sort numerically). Use Arrow `sort_to_indices` with `SortOptions { nulls_first: false }`, and a custom comparator path for floats if the kernel does not give the order above.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(sidecar): session, load cap and sorting`.

### Task 5: Protocol loop and binary

**Files:**
- Create: `intellij/bigdata-file-viewer/sidecar/src/protocol.rs`, `intellij/bigdata-file-viewer/sidecar/src/main.rs`
- Test: `intellij/bigdata-file-viewer/sidecar/tests/protocol.rs`

**Interfaces:**
- Consumes: `Session` (Task 4). Wire format section above.
- Produces: binary `bdfv-sidecar`. It reads commands from stdin, writes frames to stdout, and handles `cancel` by setting the target request's `AtomicBool` while that request runs on a worker thread. `fn write_frame(out: &mut impl Write, kind: u8, payload: &[u8])` and `fn read_frame(inp: &mut impl Read) -> io::Result<(u8, Vec<u8>)>`.

- [ ] **Step 1:** Write failing tests that spawn the built binary: `open_flat_parquet_reply`, `page_returns_status_then_arrow_frame` (decode the IPC bytes with the arrow crate and assert row count), `sort_then_page_is_ordered`, `open_corrupt_returns_error_frame_kind_corrupt`, `cancel_stops_long_load` (use the large generator at 2M rows), `path_with_spaces_and_non_ascii_opens` (copy a fixture to `dir with spaces/données.parquet`).
- [ ] **Step 2:** `cargo test --test protocol`. Expected: FAIL.
- [ ] **Step 3:** Implement the loop. Unexpected panics are caught per request and returned as `io` errors. The process stays alive for the next command.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(sidecar): stdio protocol loop`.

### Task 6: Plugin scaffold, file types, stub editor

**Files:**
- Create: `intellij/bigdata-file-viewer/plugin/` from the IntelliJ Platform Plugin Template (Gradle, `plugin.xml`, `settings.gradle.kts`), `.../AvroFileType.kt`, `.../ParquetFileType.kt`, `.../BigDataEditorProvider.kt`, `.../BigDataEditor.kt`
- Test: `intellij/bigdata-file-viewer/plugin/src/test/kotlin/.../FileTypeTest.kt`

**Interfaces:**
- Produces: package `dev.idextensions.bigdatafileviewer`, plugin id `dev.idextensions.bigdata-file-viewer`. `BigDataEditorProvider : FileEditorProvider, DumbAware` accepts files of the two types, policy `HIDE_DEFAULT_EDITOR`. `BigDataEditor(project, file) : UserDataHolderBase, FileEditor` showing a placeholder label for now.

- [ ] **Step 1:** Failing test `provider_accepts_avro_and_parquet_only` (a `.txt` file is rejected, `.avro`/`.parquet` accepted) and `file_types_register_by_extension`.
- [ ] **Step 2:** `./gradlew test`. Expected: FAIL.
- [ ] **Step 3:** Scaffold from the template, set the `sinceBuild`/`untilBuild` range, and register the file types and provider in `plugin.xml`. Mark the file types binary so the IDE never tries to load them as text.
- [ ] **Step 4:** `./gradlew test`. Expected: PASS. `./gradlew runIde` opens the placeholder tab for a fixture file.
- [ ] **Step 5:** Commit: `feat(plugin): scaffold, file types and editor provider`.

### Task 7: Arrow Java spike (gate for Tasks 8-10)

**Files:**
- Create: `intellij/bigdata-file-viewer/plugin/src/test/kotlin/.../ArrowDecodeSpikeTest.kt`, temporary spike notes in the PR description (not a committed doc)

**Interfaces:**
- Produces: `class ArrowFrameDecoder { fun decode(ipc: ByteArray): DecodedPage }` with `DecodedPage(columns: List<String>, rows: List<List<Any?>>)`. Primitive columns map to `Boolean`/`Long`/`Double`/`String`, nulls to `null`.

- [ ] **Step 1:** Failing test `decodes_page_frame_from_sidecar_fixture`: a committed IPC byte capture of the `flat` fixture page decodes to the known values.
- [ ] **Step 2:** `./gradlew test`. Expected: FAIL.
- [ ] **Step 3:** Add `arrow-vector` and `arrow-memory-unsafe` (or `-netty`, builder picks what works) and implement the decoder. Then verify inside a sandbox IDE (`runIde`) that decoding works with the IDE's own classloader and `java.nio` access.
- [ ] **Step 4:** Tests pass, and the `runIde` check passes. **If it does not work inside the IDE,** stop and report. The fallback is to replace the `A` frame with a simple binary or JSON page format. Only Task 5's page reply and this decoder change.
- [ ] **Step 5:** Commit: `feat(plugin): Arrow IPC decoder`.

### Task 8: Sidecar client and lifecycle

**Files:**
- Create: `.../SidecarLocator.kt`, `.../SidecarClient.kt`
- Modify: `intellij/bigdata-file-viewer/plugin/build.gradle.kts` (task `buildSidecar` runs `cargo build --release` and copies the binary into the sandbox/plugin resources under `bin/<os>-<arch>/`)
- Test: `.../SidecarClientTest.kt`

**Interfaces:**
- Consumes: `ArrowFrameDecoder` (Task 7), wire format.
- Produces: `class SidecarClient(binary: Path) : Disposable` with `suspend fun open(path: String): OpenInfo`, `suspend fun page(offset: Int, limit: Int): DecodedPage`, `suspend fun sort(column: String?, desc: Boolean)`, `suspend fun loadAll()`, `fun cancel(requestId: Int)`. Failures throw `ViewerException(kind: String, message: String)`. `dispose()` kills the process (destroy, then destroyForcibly after 2 s). `object SidecarLocator { fun binaryPath(): Path }` extracts the matching bundled binary to the IDE system dir on first use and marks it executable.

- [ ] **Step 1:** Failing tests: `open_and_page_flat_fixture`, `corrupt_fixture_throws_viewer_exception_corrupt`, `dispose_kills_process`, `sidecar_killed_mid_request_throws_io_not_hang` (kill the child during a `page`), `file_deleted_after_open_gives_io_error`.
- [ ] **Step 2:** `./gradlew test`. Expected: FAIL.
- [ ] **Step 3:** Implement with `ProcessBuilder`, one reader thread parsing frames and completing request futures by `id`. Never block the EDT, and assert off-EDT in debug.
- [ ] **Step 4:** Tests pass.
- [ ] **Step 5:** Commit: `feat(plugin): sidecar client, locator and cargo wiring`.

### Task 9: Paged model and sort state

**Files:**
- Create: `.../PagedTableModel.kt`, `.../SortState.kt`
- Test: `.../PagedTableModelTest.kt`, `.../SortStateTest.kt`

**Interfaces:**
- Consumes: `SidecarClient` (Task 8).
- Produces: `class SortState { fun click(column: Int): SortState }` cycling asc, desc, off, and a new column starts at asc. `class PagedTableModel(client: SidecarClient, info: OpenInfo, scope: CoroutineScope) : AbstractTableModel` with `pageSize = 500`, `getValueAt` returning cached rows or `null` and scheduling the page fetch, `fun applySort(state: SortState)` which clears the cache and fires `fireTableDataChanged`. `val notice: StateFlow<String?>` holds "sorted over first N of M rows" when `info.capped` and a sort is active. All table events fire on the EDT.

- [ ] **Step 1:** Failing tests with a fake client: `sort_cycles_asc_desc_off`, `new_column_resets_to_asc`, `missing_page_is_fetched_once`, `notice_shown_only_when_capped_and_sorted`, `row_count_uses_loaded_when_total_unknown`.
- [ ] **Step 2:** `./gradlew test`. Expected: FAIL.
- [ ] **Step 3:** Implement with an LRU page cache (max 20 pages).
- [ ] **Step 4:** Tests pass.
- [ ] **Step 5:** Commit: `feat(plugin): paged table model and sort state`.

### Task 10: Editor UI

**Files:**
- Modify: `.../BigDataEditor.kt`
- Create: `.../StatusBarPanel.kt`, `.../ErrorPanel.kt`, `.../GridView.kt`
- Test: `.../BigDataEditorTest.kt` (using `BasePlatformTestCase`)

**Interfaces:**
- Consumes: `SidecarClient`, `PagedTableModel`, `SortState`.
- Produces: the editor opens the file in a background `Task.Backgroundable` with cancel (progress shown), then swaps the content to a `JBScrollPane(JBTable)`. Header click calls `SortState.click` then `applySort`, and a sort arrow shows in the header. A bottom panel shows path, rows (or "counting…"), columns, format, and the sort notice. `ErrorPanel(kind, message, onRetry)` shows the typed message and a Retry button. Cells use theme colors only (`JBUI`, `UIUtil`), numbers right-aligned, null shown as a dimmed `null`.

- [ ] **Step 1:** Failing tests: `shows_grid_for_flat_fixture` (column names and first row), `header_click_sorts_ascending_then_descending_then_clears`, `corrupt_file_shows_error_panel_kind_corrupt`, `empty_file_shows_empty_message`, `closing_editor_disposes_client`, `status_bar_shows_format_and_counts`.
- [ ] **Step 2:** `./gradlew test`. Expected: FAIL.
- [ ] **Step 3:** Implement. Sort runs in the background (progress, cancel), and the table repaints on `invokeLater`.
- [ ] **Step 4:** Tests pass. Manual: `./gradlew runIde`, open each fixture in light and dark themes and sort every column.
- [ ] **Step 5:** Commit: `feat(plugin): grid editor with status bar and error panel`.

### Task 11: Large-file acceptance

**Files:**
- Create: `intellij/bigdata-file-viewer/docs/large-files.md`
- Test: `intellij/bigdata-file-viewer/sidecar/tests/large.rs` (ignored by default, run with `--ignored`)

**Interfaces:**
- Consumes: the large generator (Task 1), `Session`.

- [ ] **Step 1:** Write the ignored test `ten_million_rows_open_within_budget`: generate 10M rows, open with the default cap, assert peak RSS stays under 1.5 GB and `open` returns in under 10 s, `page` for a late offset in under 1 s.
- [ ] **Step 2:** Run `cargo test --release --test large -- --ignored`. If it fails, tune the batch size and the cap defaults until it passes.
- [ ] **Step 3:** Manual check in `runIde` with the generated file: the IDE stays responsive while opening, scrolling loads pages, cancel works, sorting shows the cap notice.
- [ ] **Step 4:** Document the measured numbers, the cap behavior and how sort works on large files in `intellij/bigdata-file-viewer/docs/large-files.md`.
- [ ] **Step 5:** Commit: `test: 10M-row acceptance and large file docs`.

### Task 12: Packaging, CI and README

**Files:**
- Create: `.github/workflows/intellij.yml` (check the repo's existing CI first and follow it), `intellij/bigdata-file-viewer/README.md`
- Modify: `intellij/bigdata-file-viewer/plugin/build.gradle.kts`, root `README.md` (link to the new folder)

- [ ] **Step 1:** CI matrix builds the sidecar for macOS arm64/x64, Linux x64/arm64 and Windows x64 (`cargo-zigbuild` or native runners, builder's choice) and uploads each binary as an artifact.
- [ ] **Step 2:** `buildPlugin` collects all five binaries into `bin/<os>-<arch>/` inside the zip. Add a Gradle check that fails when a platform binary is missing for a release build.
- [ ] **Step 3:** Run `./gradlew buildPlugin` locally (with the local platform only) and verify the zip installs via "Install Plugin from Disk" in the sandbox IDE.
- [ ] **Step 4:** Write `intellij/bigdata-file-viewer/README.md`: install, usage, supported formats, limits (the cap and the sort notice), the sidecar architecture, and how to add a format (implement `FormatReader`, register in `open_reader`, add the extension to the plugin file types). Note that macOS signing of the bundled binary is a release-time step.
- [ ] **Step 5:** Commit: `feat: packaging, CI and README for the IntelliJ plugin`.

### Task 13: Open-source readiness and CLAUDE.md (added by the user after plan approval)

**Files:**
- Create: `intellij/bigdata-file-viewer/CLAUDE.md`, `intellij/bigdata-file-viewer/CHANGELOG.md`, `intellij/bigdata-file-viewer/THIRD_PARTY_NOTICES.md`, `intellij/bigdata-file-viewer/.gitattributes`, `intellij/bigdata-file-viewer/sidecar/rust-toolchain.toml`, `intellij/bigdata-file-viewer/sidecar/deny.toml`, `intellij/bigdata-file-viewer/plugin/src/main/resources/META-INF/pluginIcon.svg` (and `pluginIcon_dark.svg`)
- Create: `.github/ISSUE_TEMPLATE/intellij-bug-report.yml`, `.github/ISSUE_TEMPLATE/intellij-feature-request.yml`, `.github/PULL_REQUEST_TEMPLATE.md` (only if not present), `.github/dependabot.yml` entries for `cargo` and `gradle` under the new directories, `.github/workflows/intellij-release.yml`
- Modify: `intellij/bigdata-file-viewer/plugin/src/main/resources/META-INF/plugin.xml` (Marketplace description HTML, `change-notes`, vendor url/email placeholder-free, `idea-version`), root `README.md` (table row for the new plugin), root `CONTRIBUTING.md` (one short pointer to the plugin's build and test instructions)
- The repo root already has MIT `LICENSE`, `CODE_OF_CONDUCT.md`, `CONTRIBUTING.md`, `SECURITY.md`, `.editorconfig` and `.github/workflows/`: reuse and link them, do not duplicate them.

**Interfaces:**
- Consumes: the finished plugin, sidecar, fixtures and README (Task 12).
- Produces: a repository a stranger can clone, build, test, contribute to and release.

- [ ] **Step 1:** `CLAUDE.md` for the plugin directory: what the project is, the architecture in a few lines (plugin, sidecar, wire format pointer to the design doc), exact build/test/run commands (`cargo test`, `./gradlew test`, `./gradlew runIde`, `./gradlew buildPlugin`, large-file generator), the proxy/truststore note for corporate networks, conventions (no stdout from the sidecar except frames, no I/O on the EDT, errors typed, Kotlin style, commit message style without AI attribution), where specs and plans live, and "how to add a format". Keep it under ~120 lines and accurate to the repo as built (verify every command by running it or reading the build files).
- [ ] **Step 2:** `THIRD_PARTY_NOTICES.md` listing every bundled runtime dependency (Arrow Java, Jackson, FlatBuffers, and the Rust crates linked into the sidecar) with name, version, license, generated from `cargo metadata`/`cargo deny list` and the Gradle runtime classpath, plus a script `intellij/bigdata-file-viewer/scripts/gen-third-party.sh` that regenerates it. `deny.toml` allows only permissive licenses (MIT, Apache-2.0, BSD, ISC, Unicode, Zlib, CC0) and fails on advisories; run `cargo deny check` and fix or document findings.
- [ ] **Step 3:** `CHANGELOG.md` (Keep a Changelog format, `0.1.0` entry), `plugin.xml` Marketplace description (what it does, features, limits, link to the repo, no marketing claims the plugin cannot back) and `change-notes`, `pluginIcon.svg` (simple original vector icon, light and dark), `.gitattributes` (mark `*.parquet`, `*.avro`, `*.arrow` binary; `gradlew` eol=lf; `gradlew.bat` eol=crlf), `rust-toolchain.toml` pinned to the version CI uses (>= 1.88).
- [ ] **Step 4:** GitHub templates (bug report asking for IDE build number, OS/arch, plugin version, sidecar log excerpt, file schema without data; feature request), PR template (tests run, no AI attribution reminder is NOT needed), Dependabot entries, and the release workflow (tag `intellij-v*` builds the sidecar for each platform from Task 12's matrix, assembles the plugin zip, uploads it as a release asset; publishing to the JetBrains Marketplace is a documented manual or secret-gated step, never run automatically without the secret).
- [ ] **Step 5:** Link the plugin from the root `README.md` table and `CONTRIBUTING.md`. Validate: every relative link in the new Markdown files resolves (script or `markdown-link-check`), `./gradlew verifyPluginProjectConfiguration verifyPlugin` passes, YAML files parse, and the zip from `buildPlugin` contains the description, icon, change notes and no stray files.
- [ ] **Step 6:** Commit: `docs: open-source readiness files and CLAUDE.md for the IntelliJ plugin`.

### Task 14: Thorough testing and hardening (added by the user after plan approval)

**Files:**
- Create: `intellij/bigdata-file-viewer/docs/testing.md`, additional test files under `sidecar/tests/` and `plugin/src/test/kotlin/...`, `intellij/bigdata-file-viewer/scripts/e2e-smoke.sh`
- Modify: whichever source files the new tests prove wrong

**Interfaces:**
- Consumes: everything. Produces: evidence, a coverage report, and fixes.

- [ ] **Step 1:** Coverage baseline: run `cargo llvm-cov` (or `cargo tarpaulin`) for the sidecar and the Gradle `koverHtmlReport`/JaCoCo for the plugin; record line coverage per module in `docs/testing.md`. Add tests until the sidecar core (`reader`, `parquet_reader`, `avro_reader`, `render`, `sort`, `session`, `protocol`) is above 85% and the plugin's non-UI logic (`PagedTableModel`, `SortState`, `SidecarClient`, `ArrowFrameDecoder`, `SidecarLocator`) is above 80%; list any intentionally uncovered code with the reason.
- [ ] **Step 2:** Format and type matrix: a table-driven test that opens every fixture (flat, nested, nullable, logical, empty, corrupt, unsupported_codec, in both formats) through the real sidecar binary and the `SidecarClient`, and for every column of every readable fixture sorts ascending, descending and off, asserting nulls last, stable ties and that "off" restores file order; the fixture set must include a column of each type the plan lists (string, int, long, float, double with NaN/inf, boolean, timestamp millis and micros with and without zone, date, decimal, bytes, enum, union, struct, list, map, all-null column, empty strings, multi-byte and emoji strings, very long strings).
- [ ] **Step 3:** Property and fuzz tests: sidecar `proptest` for the sorter against a reference model (random null patterns, duplicate keys, NaN) and a cargo-fuzz or `proptest`-based mutation test that flips/truncates bytes of every fixture and asserts the reader returns a typed error and never panics or hangs (bounded time); the same mutation idea for the Arrow frame decoder.
- [ ] **Step 4:** Protocol and lifecycle stress: 1,000 randomized command sequences (open, page, sort, cancel, load_all, close, double open, page before open) against the sidecar asserting ordered replies and no stray stdout; kill the sidecar at random points and assert the client reports `io` and never hangs; open and close 100 clients in a loop and assert no leaked processes or threads (`pgrep`/`Process.isAlive` and thread-count checks); sidecar reading a file that is deleted, truncated or replaced mid-read.
- [ ] **Step 5:** Large-file and resource tests (build on Task 11): 10M-row Parquet and a 1M-row Avro open under the documented memory/time budgets, scrolling to the end, sorting at the cap with the notice, `load_all` hitting its budget, cancel during each; record numbers in `docs/testing.md`. Include a file with very wide rows (500 columns) and a file with one huge cell.
- [ ] **Step 6:** UI tests inside a sandbox IDE (platform test framework, `BasePlatformTestCase` with the real editor): open each fixture via `FileEditorManager`, assert the grid model values, header click cycles the sort, status bar text, the capped notice, error panels for corrupt/empty/unsupported files with Retry, theme switch (light/dark `LafManager`) rendering without exceptions, closing the tab disposes the client (process gone), opening the same file twice, and a project close with open editors. Add a headless `runIde` smoke (`scripts/e2e-smoke.sh`) that opens a fixture in a real sandbox IDE and checks the log for the loaded row count and no exceptions; run it on at least the pinned IDE and, if downloadable, one older supported build and one non-IntelliJ-IDEA IDE (for example PyCharm) via `verifyPlugin` / `intellijPlatform.pluginVerification` to prove the IDE-agnostic claim.
- [ ] **Step 7:** CI runs all of this (`cargo test`, `cargo clippy -D warnings`, `cargo fmt --check`, `cargo deny check`, `./gradlew test verifyPlugin`) on Linux and macOS, with the long tests (10M rows, fuzz iterations) in a separate scheduled or manual job. Fix every defect the new tests expose (each fix with its regression test) and record them in `docs/testing.md`.
- [ ] **Step 8:** Commit in logical pieces: `test: ...` for new tests, `fix: ...` for each defect found.

### Task 15: Senior security and engineering hardening review (added by the user, runs last)

Two independent reviewers run after Tasks 1-14 are complete, on the most capable model, each with a fresh context, the spec, the plan, the ledger's deferred-minor list and read access to the whole `intellij/bigdata-file-viewer/` tree. They run in parallel and do not see each other's findings. The controller then triages and one fix wave follows.

- [ ] **Step 1: Sr. Staff Security Engineer review.** Threat-model the plugin and the sidecar: untrusted data files (malformed Parquet/Avro, decompression bombs, huge schemas, deeply nested or recursive Avro schemas, billions-of-rows footers, path and symlink tricks), the stdio protocol (frame length abuse, id confusion, injection through file names and column names into JSON and the UI), binary extraction and execution (`SidecarLocator`: TOCTOU between hash check and exec, world-writable extraction dir, symlink or replaced binary, permissions, Windows lock behavior), process privileges and sandboxing options, resource exhaustion (memory, CPU, disk, threads, file handles), supply chain (Cargo and Gradle dependency pinning and checksums, `cargo deny`/advisories, wrapper jar checksum, GitHub Actions pinned by SHA, release workflow secrets, Dependabot), information disclosure (logs containing file paths or cell data, the bug-report template asking for data), and the JetBrains Marketplace requirements for bundled native binaries. Deliver a ranked findings list (severity, exploit scenario, file:line, fix) and apply fixes for Critical/High findings with regression tests; Medium/Low go to a documented hardening backlog in `docs/security.md`.
- [ ] **Step 2: Sr. Staff Developer review.** Whole-codebase review for correctness, concurrency, API design, error handling, naming, dead code, duplication, test quality and flakiness, IntelliJ Platform conformance (threading rules, `Disposable` hygiene, `DumbAware`, services vs objects, `plugin.xml`, deprecated and internal API use found by `verifyPlugin`, startup cost), performance (allocation per page, EDT work per paint, sidecar throughput), Rust idioms (error types, `unsafe`, clippy pedantic where useful, panics on untrusted input), cross-platform behavior (Windows paths, `.exe`, line endings, case-insensitive file systems), and maintainability (module boundaries, docs, the extension story for new formats). Deliver a ranked findings list (severity, file:line, fix); apply Critical/Important fixes with tests; log the rest in `docs/review-backlog.md`.
- [ ] **Step 3:** The controller triages both lists (dedupe, rule on conflicts, record every ruling in the ledger), dispatches one fix wave through the normal implement-then-review loop, then runs the whole-branch final review from the SDD skill.

### Task 16: Developer install guide and final squash (added by the user, runs after Task 15)

- [ ] **Step 1: Install-from-disk guide.** Write `intellij/bigdata-file-viewer/docs/install-from-disk.md` (linked from the plugin README and root README) so the user can test by hand: prerequisites (JDK 21, Rust >= 1.88 via rustup, no global Gradle needed), how to build (`cargo build`, `./gradlew buildPlugin`), the exact zip path and name, how to install in PyCharm and IntelliJ IDEA (`Settings > Plugins > gear icon > Install Plugin from Disk...`, restart), what to try (open the committed fixtures, sort every column, the large-file generator command and what to expect, the capped notice, the error fixtures corrupt/empty/unsupported-codec), how to uninstall, where the IDE logs and the sidecar logs are (`idea.log` per OS, the sidecar's stderr in the log), the sidecar extraction directory, host-platform-only zip caveat (the local build bundles only the build machine's `os-arch`; the CI release bundles all), corporate TLS-proxy note for Gradle, and a troubleshooting table (plugin not found for platform, `cargo` missing, IDE build number outside the declared range, binary quarantined on macOS: `xattr -d com.apple.quarantine` guidance without disabling Gatekeeper globally, Windows SmartScreen/AV). Verify every command in it by running it, and verify the zip installs in the sandbox IDE (`runIde` or the platform's plugin installer test).
- [ ] **Step 2: Squash.** Only after Task 15's fix wave and the final whole-branch review are clean and all tests pass. Scope decision (controller's reading of "all the commits"): squash only the commits added by this work, from `e4962c9` (the HEAD before this work started, kept untouched) to the final HEAD, into ONE commit; earlier history is not rewritten. Before rewriting: confirm the branch has no remote/upstream pushes of these commits (`git branch -vv`, `git remote -v`; if any were pushed, stop and ask), create a backup branch `backup/pre-squash-intellij-bigdata-file-viewer` at the current HEAD, run `git reset --soft e4962c9` and make a single commit with a conventional message summarizing the plugin (feature list, layout, testing), with no AI attribution lines, then verify `git diff backup/pre-squash-intellij-bigdata-file-viewer HEAD` is empty and re-run `cargo test` and `./gradlew test`. Leave the backup branch in place and tell the user how to delete it. Do not push.

---

## Self-review notes
- Spec coverage: open/grid (Tasks 6, 10), sort and nulls last (4, 9, 10), nested/logical text (3), status bar (10), large files with paging, progress, cancel and notice (5, 9, 10, 11), errors (2, 3, 5, 8, 10), `Disposable` (8, 10), Gradle zip (12), README (12), fixtures (1). The spike risk is Task 7.
- Non-goals in the spec (filtering, search, export) are not planned.
- Tasks 13 and 14 were added at the user's request after plan approval (open-source files, CLAUDE.md, thorough testing).
