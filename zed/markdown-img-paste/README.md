# Markdown Image Paste (Zed)

Paste clipboard images and image files into Markdown from Zed, with control over
the file name, where it is saved, how it is linked, and its size and format.

Zed already saves a pasted image as `image.png` next to the note. This extension
adds a second action with configurable behaviour. It does not replace Cmd+V:
Zed extensions cannot intercept paste.

## What it does

Two code actions appear in Markdown buffers:

- **Paste image from clipboard**: saves the image on the clipboard and inserts a
  link. If the clipboard holds copied files (for example from Finder or
  Explorer), every image file is imported and one link is inserted per file.
- **Import image from path**: shown only when the selection, or the path under
  the cursor, names an image file. The file is copied (the original is kept)
  and the path text is replaced by the link. In Zed, the project panel's
  "Copy Path" followed by a paste gives you a path to import.

True drag and drop is not available to extensions. Copy the file and use the
paste action, or paste its path and use the import action.

## Install

Requirements: Rust (via `rustup`), Zed.

1. Install the server so it is on your `PATH`:

   ```sh
   cargo install --path server
   ```

2. In Zed, run the action `zed: install dev extension` and choose this folder
   (`zed/markdown-img-paste`).
3. Restart Zed if it was already running, so it picks up the server on `PATH`.

## Use

Open a Markdown file, put the cursor where the link should go, and open the code
actions menu (`editor: toggle code actions`, or the lightbulb). Choose
**Paste image from clipboard**.

Keybinding: see [Manual checks](#manual-checks). Whether a key can run one
specific code action directly has not been confirmed yet.

## Settings

Add to Zed `settings.json`:

```json
{
  "lsp": {
    "markdown-img-paste": {
      "initialization_options": {
        "name": "{note}-{date}-{n}",
        "saveTo": "{note}.assets",
        "maxWidth": 1200,
        "format": "webp",
        "quality": 80
      }
    }
  }
}
```

An invalid value shows an error message and the defaults are used.

| Option | Default | Values |
|--------|---------|--------|
| `name` | `img-{timestamp}` | Tokens: `{timestamp}` (`20261128-142501`), `{date}` (`2026-11-28`), `{note}` (note file name without extension), `{n}` (1-based position within one paste), `{hash}` (first 8 hex chars of the content hash). Unknown tokens stay literal. |
| `slugify` | `true` | Lowercase the name and replace runs of other characters with `-`. |
| `onCollision` | `suffix` | `suffix` (`name-1.png`), `overwrite`, `skip` (reuse the existing file). |
| `saveTo` | `assets` | `same` (note's folder), a folder relative to the note, `{note}.assets`, `@/dir` (relative to the project root), or an absolute path. |
| `linkPlacement` | `cursor` | `cursor`, `ownLine`, `replaceSelection`, `endOfFile`. |
| `linkPath` | `relative` | `relative` or `rootRelative` (leading `/` from the project root). |
| `urlEncode` | `true` | Percent-encode spaces and non-ASCII characters in the link. |
| `maxWidth`, `maxHeight` | none | Pixels. Images are only ever shrunk, keeping the aspect ratio. |
| `scale` | `1.0` | `0.1` to `1.0`, applied before `maxWidth` and `maxHeight`. |
| `format` | `png` | `png`, `jpeg`, `webp`. JPEG flattens transparency onto white. |
| `quality` | `85` | `1` to `100`, for `jpeg` and `webp`. |
| `losslessCompress` | `false` | Optimise PNG output (slower). |
| `altText` | empty | Template with `{note}` and `{file}`. |
| `displayWidth` | none | When set, writes `<img src=... alt=... width=N>` instead of `![]()`. |

Importing a GIF or other supported file re-encodes it to the configured format;
animated GIFs keep only the first frame.

## Manual checks

These need the Zed UI and have not been run yet. Please run them after
installing, and record the outcome in `docs/spike-findings.md`.

1. The code actions appear in a Markdown buffer even when there is no
   diagnostic at the cursor.
2. A keybinding can run the action directly. Try this in `keymap.json` and
   report what it does:

   ```json
   [
     {
       "context": "Editor",
       "bindings": { "cmd-alt-v": "editor::ToggleCodeActions" }
     }
   ]
   ```

3. The `initialization_options` above reach the server (change `saveTo` and
   check the folder).
4. After choosing the action, the link appears in the buffer.
5. Drop an image file from Finder, and one from the project panel, onto the
   buffer. Note what Zed does. If it inserts a path, use **Import image from
   path** on it.

## Develop

```sh
cd server
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                              # unit tests
cargo test --features test-clipboard    # adds the stdio end-to-end tests

cd ..
cargo build --release --target wasm32-wasip2   # the extension itself
```

Layout and design: [docs/design.md](docs/design.md). The implementation plan is
in [docs/plans](docs/plans).

## Limits

- macOS is the tested platform. The code has no macOS-specific parts outside the
  clipboard crate, but Linux and Windows are untested.
- The server is not bundled: you install it with `cargo install`.
- `repository` is not set in `extension.toml`. Set it before publishing to the
  Zed extension registry.

## License

[MIT](LICENSE)
