# Review backlog

Findings of the two independent reviews at `b1605d0` (security, and design and standards) that the fix wave did not
fully close, plus gaps the fix wave itself left. Severity is the reviewer's. "Residual" means the finding is partly
fixed and the remainder is listed. Fixed findings are not repeated: see `docs/security.md` and the git log.

## Security

| ID | Severity | Item | Why deferred | Suggested fix |
|---|---|---|---|---|
| M-1 residual | Medium | Memory of a hostile file is bounded by byte budgets (512 MiB open, 1 GiB load all) but RSS is 1.7 to 2.5 times the budget while loading, and decompression bombs inside one Parquet page (GZIP `read_to_end`, Snappy declared size) were not bounded; since ZSTD support Snappy and ZSTD pages are capped at 256 MiB by a header check, GZIP is still not bounded | Needs a library change or a pre-check of column chunk metadata; the budgets already cut the common cases | Reject pages whose `uncompressed_page_size` exceeds a cap before decoding; report GZIP `read_to_end` upstream; keep dictionary columns as `Dictionary(Int32, Utf8)` instead of expanding them |
| M-1 (2) | Medium | No OS-level memory limit for the sidecar | Needs per-OS code (`setrlimit` on Unix, Job Object on Windows) and a plugin message for an aborted sidecar | `setrlimit(RLIMIT_AS or RLIMIT_DATA)` in `main.rs`; Windows Job Object with a memory limit; map an abort during `open` to a "reader ran out of memory" view |
| M-1 (sort) | Medium | Sorting a struct, list or map column renders the whole loaded column as text outside the byte budget | Sort path was not part of the budget work | Count the rendered text in the budget and refuse (typed error) above it |
| M-2 residual | Medium | The grid cache keeps decoded pages with the full cell strings (up to 10,000 chars) although the renderer uses 300 and the tooltip 2,000; the cache is 20 pages, not a byte budget | Page frames are now capped at 64 MiB, so the worst case is bounded; changing the cache shape touches the model and tests | Keep a cut display string per cell in the cache, budget the cache in bytes, fetch a full cell on demand |
| L-1 residual | Low | A file with more than a few thousand columns can still produce a page over 64 MiB at the 8-character cell floor | Needs a column-count policy | Refuse or window the columns above a limit |
| L-2 residual | Low | `SidecarLocator.binaryPath()` re-checks only "is executable" on later calls, so a binary swapped during an IDE session is not noticed | Same trust level as the user's own IDE system directory | Cache the hash with size and mtime next to the path and verify before each spawn; install to a content-addressed name |
| L-4 remainder | Low | No Gradle dependency verification (`gradle/verification-metadata.xml`) and no lock files; the foojay toolchain resolver may download JDKs | The wrapper distribution checksum is pinned; the rest needs a regeneration step on every dependency bump | `./gradlew --write-verification-metadata sha256 help`, commit, and add a CI check; lock the runtime classpath |
| L-7 | Low | An orphaned sidecar (IDE killed with `kill -9`) keeps working: after stdin closes it waits for in-flight work, and sort, Avro block scanning and one Parquet page decode do not check the cancel flag | Sidecar side, needs a hard deadline or process-group handling | After the drain grace plus a short extra period call `std::process::exit` without joining; on Linux `prctl(PR_SET_PDEATHSIG)` |
| I-1 | Info | `bdfv.sidecar.path`, `BDFV_SIDECAR_PATH` and `BDFV_CAP_ROWS` work in production builds; the child inherits the whole IDE environment | Documented as production-visible (`docs/security.md`); gating them would need a test-mode flag the tests also set | Honour them only when a dedicated, off-by-default setting is on; strip `BDFV_*` from the child environment unless tests pass them through the `env` parameter |
| I-5 | Info | The table's default transfer handler may put a `text/html` flavour with unescaped cell text on the clipboard | Not verified in a running IDE | Check what `JBTable` installs; if needed install a plain-text-only `TransferHandler` |
| I-6 | Info | The release has no build provenance and tags are not protected by the workflow; the release workflow does not run `cargo test` or `cargo deny` itself | `SHA256SUMS` is published; the rest is repository settings and workflow additions | `actions/attest-build-provenance` for the zip, tag protection rules, call the sidecar CI job from the release workflow |
| I-7 | Info | File types `Avro` and `Parquet` are registered globally and can conflict with another plugin (for example JetBrains Big Data Tools); `BigDataEditorProvider.accept` also takes non-local file systems | Needs a decision on coexistence | `file.isInLocalFileSystem` in `accept`; check for the other plugin and step aside |
| I-8 | Info | The sidecar follows symlinks; a symlink to a FIFO blocks that viewer's open until the tab is closed | Closing the tab kills the process, so the impact is one stuck tab | Refuse non-regular files in the sidecar before opening |
| Avro schemas | Low | Avro has no per-call byte stop, and Avro rows decode larger than their Arrow bytes. Named-type expansion is now bounded (100,000 nodes, 128 levels) | Sidecar report: not investigated | Add an Avro read-call byte stop |
| Avro `chain20000` parse | Low | A 20,000-record Avro schema chain costs about 200 MB RSS inside the apache-avro schema parser, before the sidecar's own limits run | It is library code | Pre-scan the schema JSON size and record count before `Reader::new`; report upstream |
| Mixed files unbounded | Medium | Small rows first, then huge rows in one row group: the chunk and decoder batch sized from the small rows read the huge rows at once. Measured: 100,000 one-byte rows then 100 x 8 MiB loaded 800 MiB against a 512 MiB budget, 2.23 GB RSS; the worst case is up to 1024 huge rows in one batch | A true bound needs row-by-row reads, which slow every normal file | Byte-bounded batch reads, or switch to row-by-row (batch of 1) when the running bytes per row diverge from the estimate by a factor, and stop after each batch that crosses the budget |
| Single-page decompression bomb | Medium | A GZIP or Snappy page that inflates to gigabytes is decoded whole by the parquet crate; the byte budgets only run after the batch | See M-1 residual | Bounded decompression (reject pages by `uncompressed_page_size`), plus an OS memory limit (see M-1 (2)) |
| Nested-column sort outside the budget | Medium | Sorting a struct, list or map column renders the whole loaded column as text, which can be several times the Arrow bytes, outside the byte budget (same as M-1 (sort)) | Sort path was not part of the budget work | Count the text in a budget and refuse above it, or sort by a bounded text prefix |
| 8-character floor, many columns | Low | A page with thousands of columns can still pass 64 MiB at the 8-character cell floor; only the 240 MiB refusal then applies (same as L-1 residual) | Needs a column-count policy | Window the columns or refuse above a count |
| macOS signing | Info | The macOS sidecar is ad-hoc (linker) signed, not Developer ID signed or notarized | Needs an Apple developer account and a signing step in CI | Sign and notarize the macOS binaries in the release workflow |

## Design and standards

| ID | Severity | Item | Why deferred | Suggested fix |
|---|---|---|---|---|
| M1 | Minor | `SidecarConnection` seam: the editor still depends on the concrete `SidecarClient` and its `Process` (`client.process.isAlive`, `onExit()`), and keeps three mutable test hooks (`openCall`, `loadAllCall`, `pageSourceFor`) | The ViewState refactor was done instead; the 29 editor tests use the hooks and would all change | `interface SidecarConnection : PageSource, Disposable { open, loadAll, cancel, lastLongRequestId, isAlive, onExit }`, `clientFactory: (Path) -> SidecarConnection`; tests pass a decorator and the hooks go away |
| M6 | Minor | `awaitCancellable` polls the indicator every 50 ms from a detached scope, `waitForSort` polls a latch every 100 ms | Correct today (session disposal always completes the call) | Migrate to `withBackgroundProgress` with coroutine cancellation and delete `CancelRelay` and the latch; at least launch in `session.scope` |
| M7 | Minor | `SidecarLocator` re-implements plugin metadata (opens its own jar, regex on `plugin.xml`) | Works and is tested | `PluginManagerCore.getPlugin(PluginId.getId(...))` for `pluginPath` and `version` |
| M10 | Minor | `sidecar/src/avro_reader.rs` mixes five concerns in about 900 lines (`build` was shortened by splitting out struct, list and map) | Not urgent, sidecar side | `avro/{mod,schema,arrow,json,scan}.rs` |
| M11 | Minor | Protocol parsing is still `serde_json::Value` based (`dir` and `limit` are now strict) | The only caller is the plugin | A `Command` enum with `serde` derive (serde was removed as unused; re-add it for this) |
| M9 (rest) | Minor | Sidecar duplication left after the helper dedupe: struct-column extraction is copied (`avro_reader.rs` `build_struct` and `batch_of`), `File::open(..).map_err(Io)` is copied 4 times, the cancel check `if cancel.load(..)` is copied 5 times | Sidecar side, mechanical | `batch_of` calls `build`; `impl From<io::Error> for ViewerError`; one `check_cancel` in `reader.rs` |
| M12 | Minor | `Session::page` still falls back to an empty page and an `eprintln` when `take_record_batch` fails, instead of an `io` error to the plugin | Believed unreachable by construction | Return `Result` and reply `io` |
| M14 | Minor | Rust module cycle `reader` and the format readers (`open_reader` lives next to the trait) | Allowed by Rust | Move `open_reader`, `Guarded` and `guard` to `formats.rs` |
| M15 | Minor | The fixture lists exist in five places (`testsupport.rs`, `FixtureMatrixTest`, `FixtureEditorTest`, `e2e-smoke.sh`, `tests/fixtures.rs`); the README now lists them, a manifest would remove them | Manual steps are documented | One `fixtures/manifest.txt` read by all of them |
| M16 | Minor | User-visible strings are hard-coded, no message bundle; the status bar tooltip hard-codes a memory figure | English-only 0.1 | `BigDataViewerBundle` (`DynamicBundle`) and `@Nls`; link the tooltip to `docs/large-files.md` instead of a number |
| M17 | Minor | Gradle: no version catalog (Arrow version twice), two blocks each for `tasks.test`, `tasks.buildPlugin`, `PrepareSandboxTask` | Cosmetic | `gradle/libs.versions.toml` or one `val arrowVersion`; merge the paired blocks |
| M18 | Minor | `waitUntil` is copied into 4 test classes and the fixture-path helper into 6; 80+ `!!` in tests | Test-only | One `TestSupport.kt` (`fixture`, `copyToProject`, `waitUntil`) |
| Info | Info | Jackson (4 jars) and commons-codec come in through `arrow-vector`; excluding them was not tested | Needs a runtime experiment | Exclude and run the smoke script; saves about 2.3 MB |
| Info | Info | `SidecarClient` and `PagedTableModel` are disposed by `EditorSession`, not registered in the `Disposer` tree | No leak found; covered by lifecycle tests | `Disposer.register(session, client)` |
| Info | Info | `loadAll()` is `internal` so tests can start it off the EDT; the `close` protocol command is never sent (disposal kills the process); the VFS listener ignores deletion of a parent directory | Deliberate or harmless | Document in the design notes or remove `close` |
| detekt | Info | Only ktlint was added (Spotless). Complexity rules (`LongMethod`, `NestedBlockDepth`, `SwallowedException`) are not enforced | Gold-plating for about 2,500 lines | Add detekt with a baseline and those rule sets only |

## Filters and Export Data (deferred Minor items)

Found by the per-task reviews of the filter and export work and not fixed. Security-relevant residual risks of the export
are in `docs/security.md` ("Export write path"); they are not repeated here.

### Sidecar

| Item | Detail | Suggested fix |
|---|---|---|
| Filter and sort timing tests | `cancel_during_filter_reports_cancelled_and_keeps_the_previous_view` (`tests/protocol.rs`, about lines 395 to 431) passes without checking anything about the cancel if the filter wins the race (it then only checks that the process still answers); deterministic cancel coverage of the filter is at the session level (`tests/session.rs`, `mask_hook`). `cancel_mid_export_reports_cancelled_and_leaves_no_file` (`tests/server.rs`, about line 565) cancels after the first progress frame and can flake on a very fast machine if the 1,000,000-row export finishes first. The other timing-based cancel tests of export (`tests/export*.rs`) depend on the machine being slower than the cancel | Use the deterministic hooks (`mask_hook`) over the wire, or a test-only slow reader |
| `matched` default | `OpenInfo` and `LoadResult.matched` default to `loaded` in the plugin, which can hide a sidecar reply that omits it | Make it required on the wire reply and fail the decode if missing |
| Nested text filter | Nested columns are rendered to their full text (`render_for_filter`, nothing is cut) in windows of 1,024 rows for a filter, so a window of huge nested values is held as text at once | Done as designed; a sub-field filter is a feature request (see below) |
| Export window sizing | Export windows are sized from the output bytes per row of the previous window (first window one row, at most 8x growth, about 4 MiB a window). A row whose output is much smaller than its Arrow memory (for example a nested value whose children are mostly hidden by nulls) is not measured by its memory | Also count the gathered batch's memory when the view is a copy |
| Date parsing | Dates and timestamps for filter values are parsed by hand-written code (`filter.rs`), no `chrono` | Replace with a crate if one is added for another reason |
| Source identity | `check_not_source` skips the identity check when `file_id(source)` fails (the canonical path comparison still runs); the source identity is recomputed from the path at export time, not recorded at open | Record device and inode at `open` and compare those |
| Windows | `file_id` (volume serial and file index) was only compiled in a scratch crate; no CI run has exercised it on Windows | Add a Windows-only hardlink test and let CI run it |
| `overwrite: null` | The `export` command treats a missing or null `overwrite` as false | Reject a non-boolean |
| CSV edge cases | Transposed CSV with `header=false` and zero rows writes blank lines; dates before year 0 use an unspecified format; a transposed export of a very wide file is slow (it streams column by column) | Define the empty case, test year < 0, stream by column groups |
| Neutralisation | Checks the first character only (design decision 1) | Optional: also neutralise after a leading space or quote, behind the checkbox |
| Duplicate column names | Filters pick the first column of a name; JSON keys and the SQL column list repeat | Refuse the export for SQL, suffix names, or filter by index |
| SQL dialect | Only standard SQL | A dialect option (MySQL backticks and backslash escaping, SQL Server brackets) |

### Plugin

| Item | Detail | Suggested fix |
|---|---|---|
| Stale KDoc and wrap | `PagedTableModel` class doc and `BigDataEditor` near line 45 are out of date; an ugly ktlint wrap in `BigDataEditor` (about lines 328 to 336) | Edit the text and re-wrap |
| Duplicate preamble | `startSort` and `startFilter` share a preamble (`runModelChange` covers part of it); `startExport` is a third variant | Fold into one `runBusyTask` |
| Filter popup | Enter handling has two paths and is untested; FQNs and a strut hack in `FilterPopup`; initial focus lands on the hidden value field; the funnel is mouse-only (no keyboard route); `HtmlInjectionTest` has a vacuous `valueField` assertion; `GridView` is built with a named constructor argument | Clean up with a keyboard route (header focus plus a key to open the popup) |
| Filter input | A decimal with more than 76 digits is accepted by the popup (the sidecar banner reports it); Kotlin `trim` and Rust `trim` differ on U+001C to U+001F | Share one whitespace rule |
| Export dialog: requests | In-flight preview and Copy ids are not cancelled when the dialog closes, and `previewRequestId` is never reset; the dialog keeps the client it was built with if the editor reloads | Cancel on dispose, re-read the client |
| Export outcome | A failed ordinary export waits 200 ms for process exit. When a Reload or close ends the session during an export, the balloon says `Export stopped, no file was written` unless the success reply arrived; a kill that lands after the rename but before the reply would make that wrong | Drop the wait when the process is alive; check the target's identity after a kill |
| Export path | `Files.exists` runs on the EDT (slow network drives) | Check off the EDT |
| KDoc | A misleading KDoc in `ExportDialog` (near the end of the file) | Fix |
| Timing tests | `ExportTask` cancel-mid-export is tested against a fake sidecar only | Add a real-sidecar cancel test |

### Features not built (non-goals of the first version)

| Item | Detail |
|---|---|
| Filter pushdown into the scan | Filters cover the loaded rows only; pushing the predicate into the Parquet row-group statistics and the Avro scan would let a filter see rows beyond the 2,000,000 loaded without Load all |
| Regex and expression filters | No regular expressions, no query language, no saved filters |
| Export to Parquet or Avro | Export covers CSV, JSON and SQL only |
| Filters on nested sub-fields | Struct, list and map columns filter on their rendered text only |

## Gaps left by the fix wave

| Item | Detail | Suggested fix |
|---|---|---|
| H-1 in a real IDE | The regression test paints the real `JBTable`, header renderer and a `JToolTip` and sees zero connections. The IDE's own tooltip manager and expandable-cell popup were not exercised in a running IDE | `./gradlew runIde`, open a Parquet file whose first cell is `<html><img src=http://127.0.0.1:8000/x>`, watch `python3 -m http.server 8000`; also hover a truncated cell |
| Sidecar changes on the plugin side | The sidecar byte budgets, per-page cell cap and strict `dir`/`limit` parsing were built by the sidecar half; the plugin tests were run against them but the capped-by-bytes notice path was not looked at in a real window | Open `dict_bomb.parquet` style files in `runIde` |
| Test helper copies | `HtmlInjectionTest` adds one more local sensor server helper | Move into `TestSupport.kt` with M18 |
| ktlint rule set | `ktlint_standard_function-naming` is disabled for all files (tests use backtick names); the `intellij_idea` code style is used | Scope the exception to `src/test` when Spotless supports a second target for Kotlin |
| Export window sizing, mixed rows | Window size adapts from the previous window's average output bytes, so many small rows followed by huge rows can gather one full 4,096-row window of huge rows (bounded by the loaded data) | Cap the next window from the largest row seen, or from Arrow memory size |
| Copy during Load all | The Copy generation counter is bumped when Load all finishes, not when it starts, so a Copy reply arriving mid Load all can put pre-Load-all text on the clipboard | Bump the generation at Load all start as well |

## History note

Commit `3e2ab3b` (style: ktlint formatting) does not compile on its own: ktlint stripped the BOM character literal from `DisplayText.kt`. `1685b19` fixes it. History is not rewritten except by the final squash.
