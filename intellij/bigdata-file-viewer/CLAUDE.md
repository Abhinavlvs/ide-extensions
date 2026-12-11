# bigdata-file-viewer (IntelliJ plugin)

Sortable, filterable table view of Parquet and Avro files in IntelliJ-based IDEs with export to CSV, JSON and SQL. A Kotlin plugin
draws the grid; a Rust program (the sidecar, `bdfv-sidecar`) reads the file. The plugin never modifies source files; it writes only
the file the user exports to, at a path the user chooses (see `docs/security.md`). User docs:
[README.md](README.md). Repo-wide rules: [../../CONTRIBUTING.md](../../CONTRIBUTING.md).

## Layout

- `plugin/`: Kotlin plugin, Gradle build (`build.gradle.kts`, `gradle.properties`). Package `dev.idextensions.bigdatafileviewer`.
- `sidecar/`: Rust crate. `protocol.rs` command loop, `session.rs` loaded rows, sort and filter view, `filter.rs`, `export.rs` (CSV, JSON, SQL writers, safe file target), `reader.rs`
  (`FormatReader` trait), `parquet_reader.rs` (codecs: uncompressed, Snappy, GZIP, ZSTD; page header size check), `avro_reader.rs`, `error.rs` (`ViewerError`).
- `fixtures/`: small committed Parquet/Avro files used by both test suites (written by `gen_fixtures`).
- `docs/large-files.md`: row caps, memory measurements, how to reproduce. `scripts/`: licence tooling.
- `docs/install-from-disk.md`: build the zip and install it into an IDE from disk, what to try, troubleshooting.
- Design: [../../docs/superpowers/specs/2026-12-11-bigdata-file-viewer-design.md](../../docs/superpowers/specs/2026-12-11-bigdata-file-viewer-design.md);
  plan: [../../docs/superpowers/plans/2026-12-11-bigdata-file-viewer.md](../../docs/superpowers/plans/2026-12-11-bigdata-file-viewer.md).

## Architecture

- One sidecar process per open editor. Commands are JSON lines on stdin (`open`, `page`, `sort`, `filter`,
  `export`, `export_text`, `load_all`, `cancel`, `close`). `export` writes a file and sends progress frames
  (`{"id", "progress"}`) before the final reply; `export_text` returns the text (capped at 16 MiB, `truncated` flag). Replies are frames on stdout: 4-byte big-endian length, 1-byte kind
  (`J` JSON, `A` Arrow IPC page), payload. The exact wire format is in the design doc.
- Rows stay in the sidecar as Arrow arrays; the IDE caches at most 20 pages of 500 rows.
- Caps: 2,000,000 rows on `open`, 10,000,000 with `load_all`. Sort, filter and export cover loaded rows only.
- `SidecarLocator` finds the bundled `bin/<os>-<arch>/bdfv-sidecar[.exe]`.

## Commands

Prerequisites: JDK 21, Rust via rustup (`sidecar/rust-toolchain.toml` pins 1.100.1; minimum is 1.88).

```sh
# sidecar/
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
cargo deny check                 # licences and advisories (cargo install cargo-deny --locked)
cargo run --bin gen_fixtures -- ../fixtures            # regenerate committed fixtures
cargo run --release --bin gen_fixtures -- --large /tmp/big.parquet --rows 10000000   # not committed
cargo run --release --bin gen_fixtures -- --large-avro /tmp/big.avro --rows 1000000   # streamed Avro
# plugin/
./gradlew test                   # builds a debug sidecar first
./gradlew test --tests '*LargeFileTest*' -Dbdfv.large=true   # opt-in, see docs/large-files.md
./gradlew test jacocoTestReport jacocoNonUiCoverage   # coverage: build/reports/jacoco/test/html, 80% gate for the non-UI classes
./gradlew runIde                 # sandbox IDE with the host's sidecar
./gradlew buildPlugin            # build/distributions/*.zip, host platform sidecar only
./gradlew buildPlugin -PsidecarBinariesDir=<dir>   # all five platforms, no cargo (what CI does)
./gradlew verifyPluginProjectConfiguration verifyPlugin   # pinned, oldest 2026.2, newest 2026.2 and PyCharm (downloads the IDEs on first use)
# intellij/bigdata-file-viewer/
scripts/gen-third-party.sh       # regenerate THIRD_PARTY_NOTICES.md and THIRD_PARTY_LICENSES.txt after dependency changes (shipped in the zip; buildPlugin checks)
scripts/e2e-smoke.sh             # headless sandbox IDE opens every fixture (about 15 s per fixture, 15 fixtures); flat.* also filter and export; see docs/testing.md
scripts/check-sql-with-sqlite.sh <dir> <rows>   # CI helper: loads exported .sql files into sqlite3 when installed (skips otherwise)
# sidecar/ (long): BDFV_LARGE_DIR=<dir> cargo test --release --test large -- --ignored --nocapture   # includes 2M-row filter and export tests
```

CI: `.github/workflows/intellij-bigdata-file-viewer.yml`. Release: pushing a tag `intellij-vX.Y.Z`
(must equal `version` in `plugin/gradle.properties`) runs `.github/workflows/intellij-release.yml`,
which creates a GitHub release with the zip. Marketplace upload is manual.

## Corporate TLS proxy

If Gradle or cargo cannot download because a proxy re-signs TLS, point the Gradle JVM at a truststore
with the proxy root (`GRADLE_OPTS="-Djavax.net.ssl.trustStore=... -Djavax.net.ssl.trustStorePassword=..."`)
and cargo at a PEM bundle (`CARGO_HTTP_CAINFO`). Keep truststores and proxy settings out of git.

## Conventions

- The sidecar writes files only through `export` (temp file with `create_new` 0600, then rename; see `docs/security.md`). Any new
  write path needs the same safety rules and a security note.
- The sidecar writes only protocol frames to stdout. Logs go to stderr. Never `println!` there.
- No blocking I/O or waiting on the EDT. Sidecar calls run in background tasks and results are applied with `invokeLater`.
- Errors are typed: use `ViewerError` variants (`Corrupt`, `UnsupportedCodec`, `Empty`, `Io`,
  `Cancelled`) so the plugin shows the matching view. No string matching on messages. In Kotlin the kind is the
  `ErrorKind` enum, parsed once in the sidecar reply reader (`viewerExceptionFromReply`).
- Readers check the cancel flag between chunks or row groups.
- Kotlin: official style, 4-space indent and 140 columns (`../../.editorconfig` `[*.{kt,kts}]` for the IDE, the same values in the `spotless` block of
  `plugin/build.gradle.kts` for CI), formatted and checked by ktlint through Spotless (`./gradlew spotlessApply` / `spotlessCheck`), no wildcard imports, KDoc
  on non-obvious classes. Rust: `cargo fmt`, clippy clean with `-D warnings`.
- Tests ship with the change. Large tests are opt-in and serialized.
- Commits: Conventional Commits (`feat(sidecar): ...`, `fix(plugin): ...`, `docs: ...`). Do not add AI
  or co-author attribution lines to commits or pull request text.
- Keep the plugin description in `plugin.xml`, `README.md` and `CHANGELOG.md` accurate to what the
  code does. Update `CHANGELOG.md` for user-visible changes.

## How to add a format

Full steps are in [README.md](README.md#how-to-add-a-new-format). Short form: implement
`FormatReader` in `sidecar/src/<format>_reader.rs`, add it to `open_reader` in `reader.rs` and
`lib.rs`, add a `FileType` plus `<fileType>` in `plugin.xml` and `SUPPORTED_EXTENSIONS`, add fixtures
to `gen_fixtures`, register the fixtures in every fixture list (`testsupport.rs`, `FixtureMatrixTest`,
`FixtureEditorTest`, `scripts/e2e-smoke.sh`), then add reader and plugin tests and update the codec text
(`ErrorPanel.hintFor`, `plugin.xml`, README, CHANGELOG).
