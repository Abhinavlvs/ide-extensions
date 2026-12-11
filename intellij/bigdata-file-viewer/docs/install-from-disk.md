# Install from disk (developer guide)

How to build the plugin zip on your machine and install it into an IDE with
Settings, Plugins, Install Plugin from Disk, then try it on the fixtures.

## Prerequisites

- JDK 21 (checked with OpenJDK 21.0.12). Gradle itself is fetched by the wrapper.
- A Rust toolchain from [rustup](https://rustup.rs). `sidecar/rust-toolchain.toml`
  pins channel 1.100.1; rustup downloads it on first use (the minimum supported
  version is Rust 1.88).
- An IDE built on the IntelliJ Platform 2026.2 line or newer: `pluginSinceBuild`
  is `262` in `plugin/gradle.properties` and there is no `untilBuild`. The plugin
  depends only on `com.intellij.modules.platform`, so any IntelliJ-based IDE of
  that line should accept it (it was developed against IntelliJ IDEA 2026.2.5).
  Older IDEs refuse the zip as incompatible.

## Build

From `intellij/bigdata-file-viewer/plugin/`:

```sh
./gradlew buildPlugin
```

This compiles the plugin and runs a release `cargo build` of the sidecar
(`sidecar/target/release`). The first build is slow because it downloads Gradle,
the IntelliJ Platform and the Rust crates. The zip lands at:

```
plugin/build/distributions/Bigdata File Viewer-0.1.0.zip
```

The name contains spaces, so quote it. (A GitHub release attaches the same zip as
`bigdata-file-viewer-<version>.zip` plus a `SHA256SUMS` file; check it with `sha256sum -c SHA256SUMS`
in the download folder.) The Gradle output ends with
`This plugin zip contains the sidecar for macos-arm64 only` (or your platform).

Zip layout (checked by unzipping it):

```
Bigdata File Viewer/
  lib/    Bigdata File Viewer-0.1.0.jar and the Arrow and Jackson jars
  bin/<os>-<arch>/bdfv-sidecar      (bdfv-sidecar.exe on Windows)
```

The sidecar is stored with mode `rwxr-xr-x`. `<os>` is `macos`, `linux` or
`windows`; `<arch>` is `x64` or `arm64`.

### Platform caveat

A local build bundles only the sidecar of the machine you build on. A zip built
on an Apple Silicon Mac will not work on Linux or on an Intel Mac, and the plugin
reports `No bundled sidecar for <platform>`. To bundle several platforms, build
or download the sidecars first, lay them out as `<dir>/bin/<os>-<arch>/bdfv-sidecar[.exe]`
and pass the directory:

```sh
./gradlew buildPlugin -PsidecarBinariesDir=<dir>
```

`./gradlew verifySidecarBundle -PsidecarBinariesDir=<dir>` checks that all five
release platforms are present (and executable on Unix). CI does this for the
release zip.

### Corporate TLS proxy

If a proxy re-signs HTTPS traffic, the Gradle and cargo downloads can fail with
certificate errors. Point the tools at a truststore that contains your corporate
root CA, for example:

```sh
export GRADLE_OPTS="-Djavax.net.ssl.trustStore=/path/to/truststore.jks -Djavax.net.ssl.trustStorePassword=<password>"
export CARGO_HTTP_CAINFO=/path/to/corporate-ca.pem
```

Keep these files outside the repository and never commit them.

## Install

1. In the IDE open Settings, Plugins.
2. Click the gear icon, then Install Plugin from Disk.
3. Choose `plugin/build/distributions/Bigdata File Viewer-0.1.0.zip`.
4. Accept the prompt and restart the IDE.

On first use the plugin extracts the sidecar from the plugin directory to
`<IDE system dir>/bdfv/<plugin version>/` and marks it executable.

## What to try

Open the files in `intellij/bigdata-file-viewer/fixtures/` by double-clicking
them in the Project view (or File, Open).

| Check | How |
|-------|-----|
| Data views | `flat`, `nested`, `nullable`, `logical`, `types` in both `.parquet` and `.avro`. Nested values show as JSON-like text, nulls as a dimmed `null`. |
| Error panels | `corrupt.parquet` shows "Corrupt file"; `empty.parquet` and `empty.avro` show "Empty file"; `unsupported_codec.parquet` shows "Unsupported compression codec" with a hint to re-save with a supported codec. `zstd.parquet` opens as a normal table. Each panel has a Retry button. |
| Sort | Click a column header: ascending, descending, off on successive clicks. Clicking another column starts ascending there. Nulls stay last in both directions. |
| Status bar | Shows path, row count, column count and format, and `sorted over first N of M rows` when a sort covers only part of a capped file. |
| Filter | Click the funnel in a column header (the header text still sorts). Try `flat.parquet`: `id` between 2 and 4 shows `3 of 5 loaded rows match` and a banner `1 filter active` with `Clear all`. |
| Export | Click `Export...` in the status bar or right-click the grid and choose `Export Data...`. Pick a format, a file name in a folder you can write to, look at the preview, then `Export to File`. A balloon says `Exported N rows to <path>`; the plugin never changes the file you opened and writes only that one file. Exporting onto the opened file is refused, and an existing file is replaced only after you confirm. |
| Load all | Appears only when the file has more rows than were loaded (see below). |

### Make a large file

The generator is a binary of the sidecar crate. Run it from `sidecar/` with the
usage from `src/bin/gen_fixtures.rs`:

```sh
cargo run --release --bin gen_fixtures -- --large /tmp/big.parquet --rows 3000000
cargo run --release --bin gen_fixtures -- --large-avro /tmp/big.avro --rows 3000000
```

`--large` writes Parquet, `--large-avro` writes Avro (streamed); both take
`<path> --rows N`. Do not pass `--help`: any argument it does not know is treated
as an output directory and the committed fixtures are rewritten there. A file with
more than 2,000,000 rows opens with the first 2,000,000, and the status bar shows
the `Load all` link, which loads up to 10,000,000 rows. Loading 10M rows can use
about 1.5 GB in the sidecar (see [large-files.md](large-files.md)). The two
commands above produced files of about 145 MB (Parquet) and 135 MB (Avro) for 3M
rows. Put them outside the repository.

## Uninstall

Settings, Plugins, Installed, find Bigdata File Viewer, gear icon or the
dropdown next to it, Uninstall, restart the IDE. Optionally delete the extracted
sidecar directory `<IDE system dir>/bdfv/`.

## Logs and files

- IDE log: Help, Show Log in Finder (Show Log in Explorer or Files on other
  systems), open `idea.log` and search for `bdfv`. Extraction problems are logged
  there by `SidecarLocator`.
- The sidecar's stderr (for example the reason of a reader panic) is logged to
  `idea.log` at WARN level as `sidecar stderr: ...`. It is capped at 200 lines
  per sidecar process, each cut to 2000 characters; further lines are only counted.
- Extracted sidecar: `<IDE system dir>/bdfv/<plugin version>/bdfv-sidecar`.
  The IDE system dir is the folder that holds the IDE's `log/` directory; on macOS
  it is typically under `~/Library/Caches/JetBrains/<IDE><version>/` (not verified).

## Security prompts

- macOS: a binary that arrives in a downloaded zip may carry the quarantine
  attribute. A zip you built locally normally does not. Only if the sidecar is
  blocked, clear it on the extracted binary:
  `xattr -d com.apple.quarantine "<IDE system dir>/bdfv/<version>/bdfv-sidecar"`.
  The bundled macOS binary is not signed or notarized yet.
- Windows: antivirus may scan or quarantine `bdfv-sidecar.exe` when it is
  extracted. Add an exclusion for the `bdfv` folder in the IDE system directory
  if opening files fails right after install.

## Troubleshooting

| Symptom | Cause and fix |
|---------|---------------|
| "I/O error": `No bundled sidecar for <platform> (missing bin/<platform>/bdfv-sidecar). Bundled platforms: ...` | The zip was built on another platform. Rebuild on this machine or use `-PsidecarBinariesDir`. |
| "I/O error": `Could not extract the sidecar to <dir>: ...` | The IDE system dir is not writable or the disk is full. Check permissions. |
| "I/O error": `Could not start the sidecar (<path>): ...` | The binary is not executable, is blocked by quarantine or antivirus, or is for another CPU. See Security prompts. |
| "I/O error": `The sidecar process exited unexpectedly.` or `sidecar exited unexpectedly (...)` | The process died, often out of memory on a very large `Load all`. Click Retry; check `idea.log` and your antivirus. |
| "I/O error" for a file that is not Parquet or Avro | Only `.parquet` and `.avro` are supported. |
| "Unsupported compression codec" | lz4, brotli or lzo in Parquet. Re-save with zstd, snappy or no compression. |
| "Corrupt file" | The file is damaged or not valid Parquet/Avro. |
| Plugin is rejected as incompatible | The IDE build is older than 262. |
| Gradle or cargo certificate errors | See Corporate TLS proxy. |
