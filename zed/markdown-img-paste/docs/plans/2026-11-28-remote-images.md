# Remote images Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:executing-plans. Steps use checkbox syntax.

**Goal:** Download remote images referenced in a note into the local save folder.
**Architecture:** New `remote.rs` (find references, fetch with SSRF guard) feeding the existing `paste::run` pipeline; `paste::run` returns several edits.
**Tech Stack:** Rust, `ureq` 2 (rustls), existing server crates.
**Spec:** `docs/design.md`, section "Addendum: remote images".

## Global Constraints
- Same as the first plan (UTF-16 positions, errors via `window/showMessage`, no panics, fmt and clippy `-D warnings` clean).
- Tests use a local TCP server; they must set `allowPrivateHosts` because it listens on loopback.

## Review Focus
- URL on the clipboard that is not an image, or an HTML page: message, nothing written.
- Host resolving to loopback, private or link-local addresses: blocked by default.
- Same URL twice in one file: fetched and saved once.
- One failing URL among several: the others are still localized and the failure is reported.
- Reference with alt text, title or width: those are kept.

### Task R1: Decode bytes
- `process::decode(bytes: &[u8]) -> Result<RawImage, ProcessError>`; tests `decode_png`, `decode_rejects_text`, `decode_rejects_svg`.
### Task R2: Find image references
- `remote::ImageRef { url: String, range: Range, kind: RefKind }`, `RefKind {Markdown, Html, Bare}`; `find_image_refs(doc: &str) -> Vec<ImageRef>`; `ref_at(doc: &str, range: Range) -> Option<ImageRef>`; tests for markdown, title, angle brackets, html, bare with and without extension, non-http, UTF-16, cursor and selection.
### Task R3: Fetch with guards
- `remote::RemoteCfg { max_bytes: u64, timeout_secs: u64, allow_private: bool }` (in config as `remote`); `fetch(url: &str, cfg: &RemoteCfg) -> Result<Vec<u8>, RemoteError>`; `is_public_ip(ip: IpAddr) -> bool`; tests for ok, too big, 404, blocked private, allowed private, timeout, ip table.
### Task R4: Integrate
- `paste::Source` gains `Url`, `AllRemote`; `paste::run` returns `Result<Vec<TextEdit>, String>`; clipboard text URLs; two code actions; e2e tests for all three entry points and the review-focus cases.
### Task R5: Docs and final review
- README section, CHANGELOG, settings table; fresh reviewer on the security-relevant code.
