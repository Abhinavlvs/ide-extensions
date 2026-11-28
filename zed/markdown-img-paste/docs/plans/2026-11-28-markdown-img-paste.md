# markdown-img-paste Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Zed extension that adds a "Paste image from clipboard" code action to Markdown, with configurable name, location, link placement, size, format and alt text.

**Architecture:** A WASM Zed extension (Rust) launches a native stdio LSP server (separate Rust crate) found on PATH. The server offers the code action; on `workspace/executeCommand` it reads the clipboard, processes and saves the image, and sends `workspace/applyEdit` with the Markdown link.

**Tech Stack:** Rust 2021, `zed_extension_api`, `lsp-server`, `lsp-types`, `serde`/`serde_json`, `arboard`, `image`, `webp`, `oxipng`, `sha2`, `time`.

**Spec:** `zed/markdown-img-paste/docs/design.md`

## Global Constraints

- Extension compiles to `wasm32-wasip2`; no `cfg` directives in extension code.
- Server is a separate crate at `server/`, outside the extension's cargo workspace (own `[workspace]` table), so the WASM build never compiles it.
- Language attachment: `languages = ["Markdown"]`.
- Config read from `lsp.markdown-img-paste.initialization_options`; defaults exactly as in the design table.
- LSP positions are UTF-16 code units.
- Errors reach the user through `window/showMessage`; never panic on user input.
- macOS first; no platform-specific code outside `clipboard.rs`.
- `cargo fmt` and `cargo clippy -- -D warnings` clean; MIT license.

## Review Focus

- Clipboard holds no image (text only or empty): show a message, change nothing.
- Buffer is unsaved (no file URI): show a message, write nothing.
- Note filename with spaces or non-ASCII characters: link is URL-encoded when `urlEncode` is true and resolves.
- Save folder missing or unwritable: create it if missing; on failure show a message and insert no link.
- Cursor or selection after multi-byte or astral characters on the line: edit lands at the right place (UTF-16).

---

### Task 1: Spike (throwaway) to settle the four open risks

**Files:**
- Create: `spike/` (delete before merging), `docs/spike-findings.md`

**Interfaces:**
- Produces: written answers to risks 1 to 4 in the design doc. Later tasks depend on them.

- [ ] **Step 1: Minimal extension.** `extension.toml` (id `markdown-img-paste`, `schema_version = 1`, `[language_servers.markdown-img-paste]` with `languages = ["Markdown"]`), `Cargo.toml` (`crate-type = ["cdylib"]`, latest `zed_extension_api`), `src/lib.rs` whose `language_server_command` returns `worktree.which("markdown-img-paste-server")` or an error.
- [ ] **Step 2: Minimal server** in `spike/` that answers `initialize` (advertise `codeActionProvider` and `executeCommandProvider`), returns one code action with a command on every `textDocument/codeAction`, and on `workspace/executeCommand` sends `workspace/applyEdit` inserting `![](spike.png)` at the received range start and logs `initializationOptions` to stderr.
- [ ] **Step 3: Install.** `cargo install --path spike`, then Zed action `zed: install dev extension` on the extension folder. Run `zed --foreground`.
- [ ] **Step 4: Answer and record** in `docs/spike-findings.md`: (1) action visible with no diagnostic? (2) can a `keymap.json` binding fire it directly (try `editor::ToggleCodeActions`, and check Zed docs for a code-action-by-kind binding)? (3) are `initialization_options` received? (4) does `applyEdit` change the active buffer? (5) drop an image file from Finder, and one from the project panel, onto the Markdown buffer: what does Zed do? Also test whether `arboard` returns a file list after copying a file in Finder. Expected: five answers with the keymap snippet that works, if any.
- [ ] **Step 5: Decide and commit.** If 1 or 4 is "no", stop and bring the result to the user before continuing. Otherwise commit the findings: `git commit -m "docs: record spike findings"`.

### Task 2: Server crate and config parsing

**Files:**
- Create: `server/Cargo.toml` (with its own `[workspace]`), `server/src/main.rs` (stub), `server/src/config.rs`
- Test: unit tests in `server/src/config.rs`

**Interfaces:**
- Produces:
  - `pub struct Config` with one field per row of the design table, using enums `OnCollision {Suffix, Overwrite, Skip}`, `LinkPlacement {Cursor, OwnLine, ReplaceSelection, EndOfFile}`, `LinkPath {Relative, RootRelative}`, `Format {Png, Jpeg, Webp}`.
  - `pub fn Config::from_value(v: &serde_json::Value) -> Result<Config, ConfigError>` (`Null` yields all defaults).
  - `ConfigError` implements `Display` and names the offending key.

- [ ] **Step 1: Write failing tests:** `defaults_from_null` (name `img-{timestamp}`, saveTo `assets`, format png, quality 85, scale 1.0); `overrides_apply` (`{"format":"webp","maxWidth":800}`); `rejects_bad_scale` (`scale: 2.0` errors and the message contains `scale`); `rejects_unknown_enum` (`format:"gif"` names `format`).
- [ ] **Step 2: Run** `cargo test config` inside `server/`; expect FAIL (not defined).
- [ ] **Step 3: Implement** with serde `#[serde(rename_all = "camelCase", deny_unknown_fields)]` and validation of ranges (`scale` 0.1 to 1.0, `quality` 1 to 100).
- [ ] **Step 4: Run** `cargo test config`; expect PASS.
- [ ] **Step 5: Commit** `feat(server): parse and validate config`.

### Task 3: Naming and collisions

**Files:**
- Create: `server/src/naming.rs`
- Test: unit tests in the same file (use `tempfile` as dev-dependency)

**Interfaces:**
- Consumes: `OnCollision` from Task 2.
- Produces:
  - `pub struct NameCtx { pub now: time::OffsetDateTime, pub note_stem: String, pub counter: u32, pub content_hash: String }`
  - `pub fn render_name(template: &str, ctx: &NameCtx, slugify: bool) -> String`
  - `pub fn slugify(s: &str) -> String`
  - `pub enum Resolved { New(PathBuf), Existing(PathBuf) }`
  - `pub fn resolve(dir: &Path, stem: &str, ext: &str, policy: OnCollision) -> std::io::Result<Resolved>`

- [ ] **Step 1: Failing tests:** `renders_tokens` (`{note}-{date}` with note `My Note`, date 2026-11-28 gives `my-note-2026-11-28` when slugified); `timestamp_format` (`{timestamp}` renders `20261128-142501`); `hash_is_8_hex` (`{hash}` is the first 8 hex chars of `content_hash`); `slugify_collapses` (`"Hello  World!.png"` stem becomes `hello-world`); `suffix_on_collision` (existing `a.png` yields `a-1.png`, then `a-2.png`); `overwrite_returns_same`; `skip_returns_existing`.
- [ ] **Step 2: Run** `cargo test naming`; expect FAIL.
- [ ] **Step 3: Implement** the signatures above. Unknown tokens are left literal. `{n}` renders `ctx.counter`.
- [ ] **Step 4: Run** `cargo test naming`; expect PASS.
- [ ] **Step 5: Commit** `feat(server): name templates and collision handling`.

### Task 4: Image processing

**Files:**
- Create: `server/src/process.rs`
- Test: unit tests in the same file

**Interfaces:**
- Consumes: `Format` from Task 2.
- Produces:
  - `pub struct RawImage { pub width: u32, pub height: u32, pub rgba: Vec<u8> }`
  - `pub struct ImageOpts { pub max_width: Option<u32>, pub max_height: Option<u32>, pub scale: f32, pub format: Format, pub quality: u8, pub lossless_compress: bool }`
  - `pub struct Encoded { pub bytes: Vec<u8>, pub ext: &'static str, pub width: u32, pub height: u32 }`
  - `pub fn process(img: RawImage, opts: &ImageOpts) -> Result<Encoded, ProcessError>`
  - `pub fn load(path: &Path) -> Result<RawImage, ProcessError>` (decodes png, jpeg, webp, gif first frame, bmp; others return an error naming the extension)

- [ ] **Step 1: Failing tests** using a generated 400x200 image: `scale_half` (200x100); `max_width_keeps_ratio` (`max_width 100` gives 100x50); `never_upscales` (`max_width 1000` stays 400x200); `scale_and_max_both_apply` (scale is applied first, then the max bounds); `png_roundtrip`; `jpeg_quality_changes_size` (quality 20 is smaller than 95); `webp_encodes`; `lossless_compress_not_larger`; `rejects_zero_size` (0x0 returns an error); `load_png_and_jpeg`; `load_rejects_pdf` (error names `pdf`).
- [ ] **Step 2: Run** `cargo test process`; expect FAIL.
- [ ] **Step 3: Implement.** Resize with `image::imageops::resize` (Lanczos3). JPEG drops alpha onto white. Use the `webp` crate for lossy WebP (the `image` crate's WebP encoder is lossless only). Use `oxipng` when `lossless_compress`.
- [ ] **Step 4: Run** `cargo test process`; expect PASS.
- [ ] **Step 5: Commit** `feat(server): resize and encode images`.

### Task 5: Paths and link building

**Files:**
- Create: `server/src/insert.rs`
- Test: unit tests in the same file

**Interfaces:**
- Consumes: `LinkPlacement`, `LinkPath` from Task 2.
- Produces:
  - `pub fn save_dir(spec: &str, note: &Path, project_root: Option<&Path>, note_stem: &str) -> PathBuf` (`same` is the note's folder; `{note}.assets` expands; absolute paths pass through; otherwise relative to the note's folder)
  - `pub fn link_target(note: &Path, image: &Path, project_root: Option<&Path>, mode: LinkPath, url_encode: bool) -> String`
  - `pub fn render_link(target: &str, alt: &str, display_width: Option<u32>) -> String` (plain `![alt](target)`, or `<img src="target" alt="alt" width="N">` when `display_width` is set)
  - `pub fn build_edit(doc: &str, range: lsp_types::Range, placement: LinkPlacement, link: &str) -> lsp_types::TextEdit`
  - `pub fn render_alt(template: &str, note_stem: &str, file_stem: &str) -> String` (tokens `{note}`, `{file}`)

- [ ] **Step 1: Failing tests:** `save_dir_variants` (each of `same`, `assets`, `{note}.assets`, absolute); `relative_link` (`docs/a.md` with `docs/assets/x.png` gives `assets/x.png`); `parent_relative_link` (`../img/x.png`); `root_relative_link` (leading `/`); `url_encodes_spaces` (`my note.png` becomes `my%20note.png`); `no_encode_when_disabled`; `html_when_display_width`; `edit_at_cursor`; `edit_own_line` (adds newlines only when the line has other text); `edit_replace_selection`; `edit_end_of_file`; `utf16_positions` (cursor after `😀` on the line counts 2 code units, and the edit position is not shifted).
- [ ] **Step 2: Run** `cargo test insert`; expect FAIL.
- [ ] **Step 3: Implement** the signatures above. Convert UTF-16 columns to byte offsets only when slicing the line.
- [ ] **Step 4: Run** `cargo test insert`; expect PASS.
- [ ] **Step 5: Commit** `feat(server): paths, links and text edits`.

### Task 6: Clipboard

**Files:**
- Create: `server/src/clipboard.rs`

**Interfaces:**
- Consumes: `RawImage` from Task 4.
- Produces:
  - `pub enum ClipboardContent { Pixels(RawImage), Files(Vec<PathBuf>) }`
  - `pub fn read() -> Result<ClipboardContent, ClipboardError>`; files take priority over pixels; `ClipboardError::NoImage` is distinct from `ClipboardError::Other(String)`.
  - `pub fn path_at(doc: &str, range: lsp_types::Range) -> Option<PathBuf>`: the selected text if the range is non-empty, otherwise the whitespace-delimited token under the cursor; strips surrounding quotes, `file://`, a leading `~`, and `%20` escapes; returns `None` if the result is not an existing image file.

- [ ] **Step 1: Implement** `read` with `arboard::Clipboard` (`get().file_list()` if the spike shows it works on macOS, otherwise an `osascript` call), then `get_image`, mapping `ContentNotAvailable` to `NoImage`. Unit test `path_at` with cases: selection, cursor in a quoted path, `file://` URL, `~/` path, escaped spaces, non-image file returns `None`.
- [ ] **Step 2: Manual check.** Add a hidden `--probe-clipboard` flag in `main.rs` that prints `WxH`, `files: <paths>` or `no image`. Copy a screenshot, run it, expect `WxH`. Copy an image file in Finder, expect `files: ...`. Copy plain text, expect `no image`.
- [ ] **Step 3: Commit** `feat(server): read image from clipboard`.

### Task 7: LSP server

**Files:**
- Modify: `server/src/main.rs`
- Create: `server/src/handler.rs`
- Test: `server/tests/e2e.rs` (spawns the server binary, speaks LSP over stdio, uses a fake clipboard via env var `MIP_TEST_IMAGE=<png path>` honoured only in `#[cfg(test)]`-gated feature `test-clipboard`)

**Interfaces:**
- Consumes: everything from Tasks 2 to 6.
- Produces: the binary `markdown-img-paste-server`. Command ids `markdown-img-paste.paste` and `markdown-img-paste.importPath`, arguments `[uri, range]`. The code action "Import image from path" is offered only when `path_at` finds an image file at the range.

- [ ] **Step 1: Failing e2e tests** (feature `test-clipboard`): `offers_code_action` (the response to `textDocument/codeAction` on a `.md` URI contains a command titled `Paste image from clipboard`); `paste_writes_file_and_edits` (after the command, `assets/img-*.png` exists and the `applyEdit` request inserts a link at the range start); `no_image_shows_message` (`MIP_TEST_IMAGE` unset produces `window/showMessage` and no `applyEdit`); `unsaved_buffer_message` (an `untitled:` URI gives a message and no file); `creates_missing_dir`; `unwritable_dir_message` (a read-only dir gives a message and no edit); `bad_config_message` (an invalid option gives a message and falls back to defaults); `paste_copied_files` (two files on the clipboard give two files written and two links, one per line); `import_path_replaces_text` (selected path text is replaced by the link, file written under `saveTo`); `import_path_not_offered_for_text` (no action when the token is not an image file); `unsupported_file_message` (a `.pdf` on the clipboard gives a message and no edit).
- [ ] **Step 2: Run** `cargo test --features test-clipboard --test e2e`; expect FAIL.
- [ ] **Step 3: Implement** the handler on `lsp-server`: full-text document sync; record workspace root from `initialize`; parse `initializationOptions` with `Config::from_value`; advertise `codeActionProvider` and `executeCommandProvider`; on execute run clipboard, process, naming, write, `build_edit`, then send `workspace/applyEdit`. Every failure path sends `window/showMessage` (type Error) and returns without edits.
- [ ] **Step 4: Run** the same command; expect PASS.
- [ ] **Step 5: Commit** `feat(server): code action, paste command and apply edit`.

### Task 8: Zed extension wrapper

**Files:**
- Create: `extension.toml`, `Cargo.toml`, `src/lib.rs` (reuse from the spike, minus spike code); delete `spike/`

**Interfaces:**
- Consumes: the server binary name `markdown-img-paste-server`.
- Produces: an installable dev extension.

- [ ] **Step 1: Implement** `language_server_command`: `worktree.which("markdown-img-paste-server")`; if missing, return an error telling the user to run `cargo install --path server` (name the path in the message).
- [ ] **Step 2: Verify.** Run `cargo install --path server`, then `zed: install dev extension`, open a `.md` file, copy a screenshot, run the code action (and the keybinding from the spike findings if one worked). Expect the image saved under `assets/` and the link inserted.
- [ ] **Step 3: Verify each config option** from the design table once by hand via Zed `settings.json`; note any that do not take effect in the README.
- [ ] **Step 4: Commit** `feat: zed extension wrapper`.

### Task 9: Docs and CI

**Files:**
- Create: `README.md` (install, usage, keybinding, every option with example, troubleshooting, limits), `CHANGELOG.md`, `.github/workflows/ci.yml` at the repo root
- Modify: root `README.md` table if wording changed

- [ ] **Step 1: Write the README** from the design table and the spike findings (keybinding snippet verbatim).
- [ ] **Step 2: CI** on `macos-latest`, for pushes and PRs touching `zed/markdown-img-paste/**`: `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` in `server/`, then `cargo build --release --target wasm32-wasip2` in the extension folder.
- [ ] **Step 3: Verify locally** that the same four commands pass.
- [ ] **Step 4: Commit** `docs: readme, changelog and CI`.
