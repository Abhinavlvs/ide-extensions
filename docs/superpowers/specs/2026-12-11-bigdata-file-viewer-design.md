# bigdata-file-viewer: design

Status: draft for approval. Date: 2026-12-11.

## Intent and why
A JetBrains plugin (PyCharm and every other IntelliJ-based IDE) that opens `.avro` and `.parquet` files in a read-only editor tab and shows the records in a sortable grid. The user wants to inspect data files without leaving the IDE. Typical files are MBs, not GBs. 10M+ row files must still open without freezing the IDE or running out of memory.

## Goals
- Open `.avro` / `.parquet` from the project tree in a custom read-only editor, not the binary fallback.
- Grid with columns from the file schema. Header click cycles sort ascending, descending, off. Works for strings, numbers, booleans, timestamps. Nulls sort last.
- Nested and logical types (struct, list, map, union, enum, bytes, decimal, date/timestamp) show as readable JSON-like text.
- Status bar: file path, total rows (if known), column count, format.
- Large files: parse off the EDT, progress indicator, cancel, load in pages and load more on scroll.
- Errors (corrupt file, unsupported codec, empty file) show a message in the editor. Nothing throws into the IDE.
- `./gradlew runIde` shows the grid on sample files. `./gradlew buildPlugin` produces an installable zip.

## Non-goals (v1)
Editing or writing files. ORC/CSV/JSON (extensible, not built). Remote or cloud access (S3, HDFS). Filtering, search, export (only if cheap).

## Anti-goals
Freezing the IDE. A native crash taking the IDE down. Pulling Hadoop into the plugin. Depending on `com.intellij.modules.python`.

## Constraints
- Kotlin plugin, Gradle with the IntelliJ Platform Gradle Plugin, started from the IntelliJ Platform Plugin Template.
- Depends only on the IntelliJ Platform. Supported build range declared in `plugin.xml`/Gradle.
- Editor via `FileEditorProvider`, file types registered in `plugin.xml`.
- Grid is `JBTable` with a custom `TableModel`, theme-aware (light and dark).
- No I/O on the EDT. UI updates via `invokeLater`. `Disposable` releases the sidecar process and handles when the tab closes.
- Libraries bundled in the plugin must not clash with IDE classes.

## Approaches considered
**Parquet reader**
- A. parquet-java with minimal Hadoop shims: pure Kotlin/JVM, 8-15 MB, but shading and classloader work, and sorting is hand-written.
- B. Embedded DuckDB JDBC: SQL pushdown, but about 70-80 MB, native loading inside the IDE process, and Avro still needs Apache Avro.
- C. Hybrid of A with a later pushdown seam.
- **D (chosen). Rust sidecar process**: `parquet`, `arrow` and `apache-avro` crates, about 5-10 MB per platform. No Hadoop, no JVM classloader issues, memory outside the IDE heap, a crash only kills the child. Cost: per-platform CI builds, macOS signing, and a Rust toolchain in the build.

**Rust integration:** JNI in-process (fast, but a crash kills the IDE) versus a sidecar process (chosen, safer, cancel by killing the process).

**Large-file sort:** loaded rows only with a notice (chosen), external sort (more code), or DataFusion/DuckDB pushdown (later, behind an interface).

User chose D with the sidecar, Arrow IPC for communication, and the sort strategy below.

## Design
```
IDE (Kotlin)                                   sidecar (Rust)
FileEditorProvider -> ViewerEditor             bdfv-sidecar
  JBTable + PagedTableModel   <-- Arrow IPC -- reader trait (Parquet, Avro)
  SidecarClient (stdio)       -- JSON lines --> open / page / sort / cancel
```
- **Protocol.** Commands go to the sidecar as JSON lines on stdin: `open`, `page(offset, limit)`, `sort(column, direction | none)`, `cancel`, `close`. Replies come as Arrow IPC stream messages (schema, record batches) plus a small JSON status/error frame on stdout. Logs go to stderr only.
- **Reader trait (Rust).** `FormatReader { schema(), row_count() -> Option<u64>, read_batches(range) }`. `ParquetReader` uses the footer row count and reads row groups. `AvroReader` converts records to Arrow and counts rows by scanning block headers without decoding. New formats are new implementations of the trait plus a registry entry.
- **Sort.** The sidecar loads up to a configurable memory cap (default 2M rows, my call), sorts with Arrow sort kernels, nulls last, and serves pages from the sorted order. If the file exceeds the cap, sorting covers the loaded rows and the UI shows a visible "sorted over first N of M rows" notice. A "load all" action raises the cap up to the budget. Sort is cancellable.
- **Nested values.** Rust renders struct/list/map/union/decimal/date/timestamp/bytes to readable JSON-like strings in the batch, so Kotlin only displays text for those columns.
- **Kotlin side.** `PagedTableModel` requests pages as the user scrolls. Loading runs in a background task with a progress indicator and cancel. `SidecarClient` is `Disposable`: it kills the child process on tab close, and on IDE exit. Sidecar crash or protocol error shows an error panel in the editor with a retry action.
- **Errors.** Rust returns typed error frames (`corrupt`, `unsupported_codec`, `empty`, `io`). The editor shows a message for each. No exception reaches the IDE.
- **Packaging.** Sidecar binaries are built per platform (macOS arm64/x64, Linux x64/arm64, Windows x64) and bundled in the plugin zip. At runtime the plugin extracts the matching binary to the IDE system dir and runs it. A Gradle task invokes `cargo build` for the local platform for `runIde`.

## Risks to check first
1. **Arrow Java in the IDE.** Decoding IPC in Kotlin needs `arrow-vector`, which wants reflective access to `java.nio` and may clash with the IDE classloader. A short spike confirms this before the rest is built. Fallback: keep the sidecar and swap IPC for a simple binary or JSON page format. Only the protocol layer changes.
2. **macOS signing** of the bundled binary.
3. **Cross-compile CI** for the platform matrix.

## Testing
- Rust: unit tests for both readers, type rendering and sorting, using the fixtures.
- Kotlin: unit tests for the table model, sort state cycling, protocol decoding, and error mapping.
- Fixtures (small, committed): flat, nested, nullable, logical types, for both formats, plus a corrupt file, an empty file, and an unsupported-codec file.
- A generator script produces a 10M+ row Parquet file for the large-file acceptance check. It is not committed.

## Left to the builder
Exact supported IDE build range, page size, memory cap default, Rust crate versions, the Gradle wiring for `cargo`, repo layout (decided: `intellij/bigdata-file-viewer/` (`intellij/` is named after the IDE, next to `zed/`, and can hold more plugins later), with `plugin/` and `sidecar/` subfolders), and the README (install, usage, formats, limits, how to add a format).
