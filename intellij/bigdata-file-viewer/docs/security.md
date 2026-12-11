# Security

This page describes what the plugin and its Rust sidecar protect against, what they do not, and the limits they
enforce. Numbers come from `sidecar/src/limits.rs` and the plugin sources; the places that check them are named so
they can be verified. To report a problem see [SECURITY.md](../../../SECURITY.md) at the repository root.

## Threat model

**Untrusted input: the data file.** A `.parquet` or `.avro` file can come from a download, a pull request or a shared
drive. Everything inside it is attacker-controlled: the schema (column names, nesting depth), metadata, the footer
and block headers (row counts, sizes), compressed pages, and every cell value. The file name and path are
attacker-influenced as well.

**What an attacker could try, and the control:**

| Goal | Control |
|---|---|
| Make the IDE fetch a URL (tracking, or an SMB/NTLM leak on Windows) through `<html><img src=...>` in a cell, column name, tooltip or message | File text is drawn as plain text: `html.disable` on cell, header, status bar and banner components, escaped HTML for tooltips and error messages (`DisplayText.kt`). Test: `HtmlInjectionTest` (a local server must see zero connections) |
| Spoof what the user sees with bidi overrides or invisible characters | Shown as `{U+XXXX}` markers by code point, in cells, headers, paths, banners and logged stderr (`visibleEscapes`): C0 and C1 controls except tab, U+2028 and U+2029, every Unicode format character (bidi marks, embeddings, overrides and isolates, zero-width space, word joiner, soft hyphen U+00AD, U+2061 to U+2064, U+206A to U+206F, U+FFF9 to U+FFFB, the BOM U+FEFF, the tag characters U+E0000 to U+E007F) and unpaired surrogates. The one exception is U+200C and U+200D (ZWNJ and ZWJ), which stay so emoji ZWJ sequences and Persian text display correctly. Cutting a long cell never splits a surrogate pair |
| Exhaust memory or CPU of the machine | Row caps, byte budgets, frame and nesting limits (table below). The sidecar is a separate process, so a crash or out-of-memory there does not take the IDE down |
| Crash the sidecar with deep nesting | Schema depth limits, a 32 MiB worker stack, typed `corrupt` errors instead of a stack overflow |
| Send a frame that breaks the IDE | The plugin validates every Arrow IPC message before decoding, caps frame size, and fails only the affected request for an oversized page |
| Make the plugin run attacker code | The plugin passes the file path inside quoted JSON on stdin, never as a process argument, and the sidecar opens the data file for reading only |
| Overwrite or corrupt a file through Export Data (a hostile or careless target path: the opened file, a hardlink or symlink to it, a symlink planted at the target or at the temp name, an existing file) | The sidecar writes a temp file next to the target (`.bdfv-export-<pid>-<id>.tmp`, opened with `create_new` and mode 0600, so an existing entry of that name, a symlink included, is an error and is never followed) and renames it onto the target; the target must be an absolute path in an existing folder; an existing target is refused unless the user confirmed the overwrite in the dialog; a symlink or non-regular target is refused; the open source file is refused by canonical path (typed path, and the target's own canonical path, which resolves case and short-name aliases) and by file identity (device and inode, or volume and file index), which covers hardlinks; on any error or cancel the temp file is removed and the target is untouched; the plugin deletes its own temp file (that exact name, regular files only) if the process died first |
| Make an export file execute code in a spreadsheet (a cell such as `=cmd\|...`) | CSV: `Neutralise spreadsheet formulas` is on by default and prefixes a text cell that starts with `=`, `+`, `-`, `@`, tab or CR with `'`. Limits below |
| Make an SQL export run attacker statements when it is imported (a cell with a quote, a NUL, a backslash) | Strings are written with `''` escaping and identifiers with `""` escaping; a text value containing NUL is refused (the `sqlite3` command line tool treats NUL as the end of a string, so the next cell would run as SQL); MySQL and MariaDB need `sql_mode` `ANSI_QUOTES,NO_BACKSLASH_ESCAPES` (note at the top of every SQL file and in the dialog). Limits below |

**Out of scope.** An attacker who can already run code as the user, who can set the IDE's environment or JVM
properties, or who controls the IDE or another plugin. The sidecar is trusted by the plugin more than the file is,
but the plugin still validates what it sends (defense in depth, see below).

## What the sidecar does and does not do

- It opens the data file for reading only and never modifies it, and writes only protocol frames to stdout (logs go to
  stderr). There is no network code: no HTTP, TLS, socket or async-runtime crate is in `Cargo.lock` and the sources use
  no socket API.
- The only files it creates or deletes are the export file the user chose and the temp file next to it, and only when
  the `export` command is sent (see "Export write path"). It does not start processes and reads one environment
  variable (`BDFV_CAP_ROWS`, see "Test hooks").
- Rust panic messages go to stderr and are logged at WARN in `idea.log`; they can contain a fragment of the file's
  data. Review `idea.log` before attaching it to a bug report.
- It follows symlinks and opens whatever path it is given. A symlink to a FIFO blocks that viewer until the tab is
  closed (closing kills the process). Format errors do not echo file content.
- Library panics are caught and mapped to `corrupt`. A stack overflow or an out-of-memory abort is not catchable,
  which is why the depth limits and byte budgets exist.
- It has no OS-level memory or CPU limit (see the review backlog).

## Export write path

`export` is the one command that writes. The plugin sends an absolute path chosen in the dialog (the dialog refuses a
relative path and stays open, so a path is never resolved against the IDE's or the sidecar's working folder) and
`overwrite`, which is true only after the user confirmed replacing an existing file. The sidecar (`export.rs`, `export_to_file`):

1. Refuses a relative path, a missing or non-directory parent, a symlink or non-regular target, an existing target
   without `overwrite`, and the open file: the typed path against the source's canonical path, the target's own
   canonical path, and the file identity of source and target (hardlinks).
2. Creates `<folder>/.bdfv-export-<pid>-<request id>.tmp` with `create_new` and mode 0600, writes it through a buffered
   writer, syncs and renames it onto the target. `create_new` never follows a symlink and fails on a stale file of the
   same name, which is reported (the file is left alone, the message names it).
3. On any error and on cancel the temp file is removed and the target stays as it was. SQL export
   stops with a typed error on a NUL in text (after rows were written; the partial output is removed too).
4. After the sidecar exits the plugin deletes the temp file of that request if it is still there (only that exact name,
   only a regular file, never a link or directory) and refreshes the file system view of the target.

A hard kill of the sidecar or the IDE (`kill -9`, power loss) can leave `.bdfv-export-<pid>-<id>.tmp` next to the target
(mode 0600, partial content). It is never read or renamed later; delete it by hand.

Residual risks of the export, all accepted and documented:

- **Rename race.** Between the last check and the rename another process can create the target. With `overwrite` off the
  rename can then replace a file that appeared late (a symlink or hardlink there is replaced, not written through, so the
  data never goes into the file a link points to). An attacker who can write into the target folder is out of scope.
- **File mode.** The exported file keeps the temp file's mode 0600 on Unix (not the umask default, and an overwritten
  file's old mode is not kept). On Windows the folder's ACL decides.
- **`export_text` truncation.** The preview and Copy text is capped at 16 MiB (`MAX_EXPORT_TEXT_BYTES`) and the cut can
  fall in the middle of a row. The reply says `truncated`; Copy is disabled then and the dialog points to Export to File,
  so a cut text never reaches the clipboard. The file export is not capped.
- **MySQL and MariaDB.** SQL files use standard SQL escaping (quote doubling, double-quoted identifiers). With the default
  `sql_mode` a backslash in a text value is an escape character there and can end a string early, so hostile text could
  run as SQL. The file starts with a comment naming the required `sql_mode` (`ANSI_QUOTES,NO_BACKSLASH_ESCAPES`) and the
  dialog shows the same note; there is no dialect option. Review an SQL file from an untrusted source before importing it.
- **SQLite and SQL Server.** Dates and timestamps are standard SQL `DATE '...'` and `TIMESTAMP '...'` literals, which SQLite
  and SQL Server do not accept (the import fails; nothing runs that should not). SQL timestamps are the instant in UTC cut to
  microseconds, without the zone; CSV and JSON keep the full grid text.
- **NUL.** SQL export refuses a text value or column name with a NUL (typed `io` error naming the column and row). CSV and JSON write it
  (CSV raw, JSON as `\u0000`); some consumers stop reading at it.
- **CSV formula neutralisation** checks the first character of a text cell only, so a value like `1+cmd` is not changed
  and a cell that spreadsheets split into several cells (a CSV delimiter inside quotes is safe, other separators are not)
  is out of scope. It applies to text cells, not to numbers (a negative number is not prefixed). It is a checkbox: turned off, the data is
  written exactly as it is.
- **JSON numbers.** int64 is a JSON number: consumers that read numbers as doubles (JavaScript) lose precision above 2^53.
  Decimals are strings. Non-finite floats are the strings `NaN`, `inf` and `-inf`.
- **Duplicate column names** are written as they are: duplicate keys in JSON objects and a column list with a repeated
  name in SQL (invalid there).
- **Windows file identity.** The hardlink check on Windows (`GetFileInformationByHandle`) was compiled in a scratch crate
  and is not run by CI; the canonical-path checks apply on every platform.
- **Source identity** is recomputed from the source path when the export runs. If the source file was replaced meanwhile
  (a rename or a symlink swap), the checks compare against the file now at that path, not against the one that was
  opened.
- **Filter cost.** A filter keeps a match mask of 1 bit per loaded row and the view (matching row indices, 4 bytes per
  matching row), plus the sort's 4 bytes per loaded row; with 2,000,000 loaded rows that is at most 8 MB per structure
  and at most 40 MB at 10,000,000. These are not counted against the byte budgets. Filtering a struct, list or map column
  renders it as text in windows of 1,024 rows, outside the byte budget (the same caveat as sorting those columns).

## Resource limits

| Limit | Value | Enforced in | When exceeded |
|---|---|---|---|
| Rows loaded by `open` | 2,000,000 | sidecar `limits.rs` (`DEFAULT_CAP_ROWS`) | the file is shown as capped |
| Rows after `Load all` | 10,000,000 | `LOAD_ALL_BUDGET_ROWS` | stays capped |
| Decoded bytes kept after `open` | 512 MiB | `OPEN_BUDGET_BYTES` | loading stops, capped, notice in the status bar |
| Decoded bytes kept after `Load all` | 1 GiB total | `LOAD_ALL_BUDGET_BYTES` | loading stops, capped |
| Bytes one read call decodes | 64 MiB | `READ_CALL_BYTES` | returns the rows read so far |
| Target size of one read chunk | 16 MiB (adaptive rows) | `CHUNK_TARGET_BYTES` | n/a |
| Characters per cell in a page | 10,000, lowered per page when the page would pass 64 MiB | sidecar `render.rs` | cut with an ellipsis |
| Page frame the sidecar aims for | 64 MiB | `PAGE_BUDGET_BYTES` | the cell cap is lowered |
| Largest frame the sidecar writes | 240 MiB | `MAX_FRAME_BYTES` | typed `io` error for that page |
| Largest frame payload the plugin buffers | 256 MiB (`SidecarClient.MAX_FRAME`) | plugin | oversized page: that request fails, the bytes are drained unbuffered, the client lives. Any other oversized frame: the client fails |
| Schema nesting (struct, list, map) | 64 levels, both formats | `MAX_SCHEMA_DEPTH` | typed `corrupt` |
| Parquet footer group depth | 129 (found by an iterative scan before the library parses it) | `MAX_PARQUET_GROUP_DEPTH` | typed `corrupt` |
| Uncompressed size one Parquet page may declare | 256 MiB (page headers are read before decoding) | `MAX_PARQUET_PAGE_BYTES` | typed `corrupt`, "over the ... byte limit" |
| Avro value decode depth | 128 (a linked list of about 40 nodes) | `AVRO_DECODE_DEPTH` | typed `corrupt`, "nesting too deep" |
| Worker thread stack | 32 MiB | sidecar | n/a |
| Protocol command line | 1 MiB, JSON depth 128, valid UTF-8 | sidecar `main.rs` | rejected with an error reply |
| Rows the sidecar filters per chunk (cancel is checked between chunks) | 65,536 | `filter.rs` `CHUNK_ROWS` | n/a |
| Rows the export gathers per window | 1 to 4,096, sized so a window is about 4 MiB of output (first window one row, then from the bytes per row, at most 8x growth) | `export.rs` `WINDOW_ROWS`, `WINDOW_TARGET_BYTES` | n/a |
| Export text buffered before a write | about 1 MiB plus one row | `export.rs` `FLUSH_BYTES` | written, then the next row |
| Rows per SQL multi-row `INSERT` | 1 to 100,000 | `MAX_ROWS_PER_STATEMENT` | typed `io` error |
| Text of `export_text` (preview, Copy) | 16 MiB | `MAX_EXPORT_TEXT_BYTES` | cut, `truncated` is true, Copy disabled |
| Pages cached in the IDE | 20 pages of 500 rows | `PagedTableModel` | least recently used page dropped |
| Text drawn per cell / tooltip | 300 / 2,000 characters | `DisplayText.kt` | cut with an ellipsis |
| Sidecar stderr in `idea.log` | 200 lines per process, 2,000 characters per line | `SidecarClient.drainStderr` | counted, then a "dropped" line |

Memory use is about 1.7 to 2.5 times the byte budget while loading, because chunks and the joined columns coexist
(a measured wide file used 1.25 GB). `docs/large-files.md` has the measurements.

Decompression. The parquet crate allocates a page's uncompressed size as its header claims it, before it looks at the
data. The sidecar therefore reads the page headers of a row group before decoding it (`check_chunk_pages`) and refuses,
as `corrupt`, a page that declares more than 256 MiB uncompressed (`MAX_PARQUET_PAGE_BYTES`) or a size that runs past
its column chunk. With that cap, Snappy (output is the declared size) and ZSTD (output cannot pass the buffer reserved
from the declared size) inflate at most 256 MiB per page. ZSTD reaches much higher ratios than Snappy (a 256 MiB page
can be a few KiB on disk), so the file size no longer says anything about the decode cost; the per-page cap, the
byte budgets after decoding and the row caps are what bound it. Not bounded (known): GZIP pages, whose decoder
(`read_to_end`) ignores the declared size, so a gzip bomb inside one page is still inflated whole; sorting a struct, list or map column renders the whole column as text outside the byte budget,
Avro rows have no per-call byte stop, and a page with thousands of columns can still pass 64 MiB (the 240 MiB
refusal then applies).

## IPC trust boundary

The plugin and the sidecar talk over the child's stdin and stdout: JSON command lines in, length-prefixed `J` (JSON)
and `A` (Arrow IPC) frames out. The plugin treats the sidecar's output as untrusted-but-honest:

- frame lengths are checked before allocation; unknown frame kinds, a missing or unexpected Arrow frame and malformed
  JSON fail the client with a typed `io` error;
- `ArrowFrameDecoder.validateFraming` walks every Arrow message with bounds checks before Arrow sees it, string
  offsets are checked before allocation, and the off-heap allocator is capped at 256 MiB; a fuzz and mutation suite
  covers the decoder (`ArrowDecoderMutationTest`);
- error kinds from the sidecar are parsed once into the `ErrorKind` enum; an unknown kind becomes a generic `io`
  error with the raw string in the message;
- the file path is quoted by Gson inside the JSON, so a name that starts with `-` or contains quotes or newlines
  cannot inject an argument or a protocol line (the sidecar is started with no arguments).

## Binary extraction and execution

The zip carries one sidecar per platform (`bin/<os>-<arch>/`). On first use `SidecarLocator` installs the one for the
host into `<IDE system dir>/bdfv/<plugin version>/` through a temp file and an atomic move, mode 0700 on Unix, and
compares SHA-256 with an existing copy. If the installed file differs and cannot be replaced (for example a locked
`.exe` on Windows), the plugin fails with a readable `io` error and does not run it. Limits: after the first
extraction the cached path is only re-checked for "is executable", not re-hashed on every start; the macOS binary is
ad-hoc signed, not Developer ID signed or notarized.

## Test hooks that exist in production builds

These are not behind a test-only flag. They have the same trust level as the IDE's own environment, but they are
real inputs:

| Hook | Effect |
|---|---|
| `bdfv.sidecar.path` (JVM system property) and `BDFV_SIDECAR_PATH` (environment) | run that executable instead of the bundled sidecar |
| `BDFV_CAP_ROWS` (environment, read by the sidecar from the IDE's inherited environment) | replaces the 2,000,000 row cap at `open`; the byte budgets still apply |

Anyone who can set these already controls the IDE process. They are documented in `docs/large-files.md` and
`docs/testing.md`.

## Supply chain and CI controls

- In this plugin's workflows (`intellij-bigdata-file-viewer.yml`, `intellij-release.yml`) actions are pinned to commit
  SHAs, checkouts use `persist-credentials: false` and the default permission is `contents: read`. The unrelated
  `zed-markdown-img-paste.yml` only got `persist-credentials: false`; its actions are not SHA-pinned (out of scope).
- The release workflow builds, tests and verifies in a read-only job. Only a minimal `publish` job holds
  `contents: write`: it downloads the artifacts and runs `gh release create`, with a `SHA256SUMS` file.
- Rust: `Cargo.lock` is committed, CI and release build with `--locked`, `cargo deny` checks advisories, bans, licenses
  and sources.
- Gradle: the wrapper distribution is pinned by `distributionSha256Sum`. Dependency verification
  (`verification-metadata.xml`) and lock files are not in place yet (backlog).
- `verifyPlugin` runs against four IDEs (the pinned one, the oldest and newest 2026.2 builds, PyCharm) and fails on
  compatibility problems, invalid plugin structure, and internal or experimental API usage.
- ktlint (through Spotless) runs in CI; the release zip is checked for the dev-only smoke command.
- Not done: build provenance attestation, protected release tags, `cargo test` and `cargo deny` in the release
  workflow itself (they run in CI on main).

## What was reviewed and how

Two independent whole-codebase reviews at commit `b1605d0` (a security review with working proofs of concept for
the findings, and a design and standards review), then a fix wave split between the sidecar and the plugin. Each
fixed finding has a regression test; the tests, their numbers and how to run them are in `docs/testing.md`. The
open items are in [review-backlog.md](review-backlog.md).

## Known limitations

- Export is not atomic against another process creating the target in the same instant, and an exported file is 0600 (see "Export write path").
- The Export Data dialog checks that the file exists on the UI thread (a slow network drive can stall the dialog briefly).
- The dialog sends the path as typed; a relative path is refused by the sidecar (`export path must be absolute`) and shows as an export error balloon.

- No OS-level memory limit for the sidecar (no `setrlimit`, no Windows Job Object).
- An orphaned sidecar (IDE killed with `kill -9`) can keep working for a while: after the input closes it waits for
  in-flight work, and sort, Avro block scanning and decoding of one Parquet page do not check the cancel flag.
- The clipboard may export cell text as HTML flavour (Swing's default table transfer handler); not verified, backlog.
- The editor is registered for non-local file systems too; the sidecar then gets a path it cannot open and reports `io`.
- Windows behaviour (UNC paths, replacing a running executable) is not tested locally; CI covers Linux and macOS for
  plugin tests.
- Reading the UI in a real window was not done by hand (headless smoke and unit tests only).
