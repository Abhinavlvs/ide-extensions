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

- **Download image from URL**: shown when the cursor or selection is on a remote
  image: `![](https://...)`, `<img src="https://...">`, or a bare `https://...`
  URL that ends in an image extension. The image is downloaded into your save
  folder. For `![alt](url "title")` and `<img>` only the URL is replaced, so alt
  text, titles and sizes are kept. A bare URL becomes a full link.
- **Localize all remote images**: does the same for every remote image in the
  file. The same URL is downloaded once. If some fail, the others are still
  localized and a message lists what failed.
- **Paste a copied URL**: if the clipboard holds no image or files but only
  `http(s)` URLs (one per line), **Paste image from clipboard** downloads them.

- **Paste image: 25% width / 50% width / centered / float left / float right**:
  presets that write an HTML `<img>` instead of `![]()`. See
  [Presets and alignment](#presets-and-alignment).
- **Paste image named from selection**: select some text first. It becomes the
  file name (`Feed Publishing` gives `feed-publishing.png`) and the alt text,
  and the link replaces the selection. Zed gives language servers no text box,
  so selecting the text is the way to name an image.
- **Paste image named from heading**: names the image after the nearest `#`
  heading above the cursor.

Nothing is downloaded unless you run one of the download actions. Opening a note never
makes a network request.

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
        "saveTo": "images/{note}",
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
| `name` | `img-{seq}` | Tokens: `{seq}` (next number in the save folder, 4 digits: `0001`, `0022`, `9999`; counts files of any type and continues from the highest, so it never reuses or reorders; 5 digits from 10000), `{timestamp}` (`20261128-142501`), `{date}` (`2026-11-28`), `{note}` (note file name without extension), `{n}` (1-based position within one paste), `{hash}` (first 8 hex chars of the content hash). Unknown tokens stay literal. |
| `slugify` | `true` | Lowercase the name and replace runs of other characters with `-`. |
| `onCollision` | `suffix` | `suffix` (`name-1.png`), `overwrite`, `skip` (reuse the existing file). |
| `saveTo` | `md-assets/{note}` | `{note}` is the note's file name without extension, so `notes.md` saves to `md-assets/notes/` next to it and each note gets its own folder and its own `{seq}` counter. Other values: `same` (note's folder), any folder relative to the note, `{note}.assets`, `@/dir` (relative to the project root), or an absolute path. |
| `linkPlacement` | `ownLine` | `ownLine`: the image always goes on its own line, with the `padding` blank lines around it; a sentence is split at the cursor if needed. `cursor`: inline at the cursor, for small images inside a sentence. `replaceSelection`, `endOfFile`. |
| `linkPath` | `relative` | `relative` or `rootRelative` (leading `/` from the project root). |
| `urlEncode` | `true` | Percent-encode spaces and non-ASCII characters in the link. |
| `maxWidth`, `maxHeight` | none | Pixels. Images are only ever shrunk, keeping the aspect ratio. |
| `scale` | `1.0` | `0.1` to `1.0`, applied before `maxWidth` and `maxHeight`. |
| `format` | `png` | `png`, `jpeg`, `webp`. JPEG flattens transparency onto white. |
| `quality` | `85` | `1` to `100`, for `jpeg` and `webp`. |
| `losslessCompress` | `false` | Optimise PNG output (slower). |
| `altText` | `image` | Alt text for the link. Template with `{note}`, `{file}` and `{text}`. Set `""` for empty alt text. The "named" actions use the selection or heading as alt text unless you set a custom template. |
| `remote` | see below | Object with `maxBytes` (default 20971520), `timeoutSeconds` (default 15) and `allowPrivateHosts` (default `false`). |
| `displayWidth` | none | `400`, `"400px"` or `"50%"`. When set, writes an HTML `<img ... width=...>` instead of `![]()`. |
| `align` | `center` | `center` (default), `left`, `right`, `top`, `middle`, `bottom`, or `null` for a plain `![](…)` image. Anything but `null` writes HTML. |
| `padding` | `{"top": 1, "bottom": 1, "left": 0, "right": 0}` | Space around an image that sits on its own line. `top` and `bottom` are blank lines (0 to 20), kept between the image and neighbouring text, and existing blank lines count, so they are never doubled. `left` and `right` are pixels (0 to 1000) and switch the link to an HTML `<img style="margin-...">`. A single number sets `top` and `bottom` only. An image pasted in the middle of a sentence is not padded. |
| `presets`, `builtinPresets`, `namedTemplate` | see "Presets and alignment" | Extra menu entries, whether to keep the built-in ones, and the name template of the two "named" actions. |

Importing a GIF or other supported file re-encodes it to the configured format;
animated GIFs keep only the first frame.

### Presets and alignment

**Centered is the default**, so a plain paste writes
`<p align="center"><img …></p>`. GitHub renders it, but Zed's own Markdown preview
does not draw HTML images. For images you want to see in Zed's preview, use
**Paste image: plain Markdown** from the menu, or set `"align": null` to make plain
`![image](…)` the default.

Markdown has no alignment, so a preset with an alignment or a display width
writes HTML: `<img src=... alt=... width="50%" align="left">`, or
`<p align="center"><img ...></p>` for `center`. GitHub renders these. Whether
Zed's own preview does is not confirmed.

Side padding (`padding.left` / `padding.right`) uses inline `style` margins. GitHub
removes `style` from Markdown, so use it only where your renderer keeps it.

`displayWidth` only changes how large the image is shown (`400`, `"400px"` or
`"50%"`). To make the saved file smaller, use `maxWidth`, `maxHeight` or `scale`.

`align` is one of `left`, `right` (text wraps around the image), `center`, or
`top`, `middle`, `bottom` (how the image lines up with the text next to it).

Every preset becomes a menu entry named `Paste image: <title>`. Add your own;
a preset can use any setting from the table above except `presets`, `remote`,
`builtinPresets` and `namedTemplate`:

```json
"initialization_options": {
  "presets": [
    { "title": "Left, 40%", "align": "left", "displayWidth": "40%" },
    { "title": "Small WebP", "maxWidth": 600, "format": "webp", "quality": 75 }
  ],
  "builtinPresets": true,
  "namedTemplate": "{text}"
}
```

`namedTemplate` is the file name template used by the two "named" actions.
It adds the token `{text}` (the selection or heading). Use `{text}-{seq}` to
number them. If a name already exists, `-1`, `-2` is added.

### Remote downloads: limits

- Only `http` and `https`. At most 5 redirects, no cookies or credentials, no
  proxy support.
- Addresses are checked where the connection is made, so redirects and DNS
  tricks cannot reach loopback, private (10/8, 172.16/12, 192.168/16),
  link-local (including 169.254.169.254), CGNAT, multicast or unspecified
  addresses. Set `remote.allowPrivateHosts` to `true` only if you need to fetch
  from an internal server.
- The body must decode as png, jpeg, gif, bmp or webp. SVG and HTML pages are
  rejected.
- Downloads are re-encoded with your `format`, `maxWidth` and `scale` settings.
- Images over 32768 px per side, or needing more than about 256 MiB to decode,
  are refused (this also applies to imported files). A small file cannot claim a
  huge image to use up memory.
- Only bare URLs and image references are touched. Links such as
  `[text](https://.../x.png)`, `<a href=...>`, `[ref]: url` definitions and
  anything inside fenced code blocks are left alone.
- If you edit the note while a download is running, nothing is inserted and a
  message asks you to run the action again. Files already downloaded stay in the
  save folder.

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

## Troubleshooting

The server writes to Zed's language server log. Open `dev: open language server
logs` and pick **Markdown Image Paste**. You will see, for example:

```
markdown-img-paste: started; folders: ["/Users/me/notes"]; format png, placement OwnLine, presets 5
markdown-img-paste: codeAction at C03.md 12:0: offered 8 actions
markdown-img-paste: markdown-img-paste.paste: 1 edit(s), 0 warning(s)
markdown-img-paste: markdown-img-paste.paste: failed: no image on the clipboard
```

No `started` line means the server is not running: run `editor: restart language
server`. No `codeAction` line after you move the cursor means Zed did not ask
for actions at that position. An empty line is one such place, so use the
code-actions key there (for example `cmd-alt-v` after binding it to
`editor::ToggleCodeActions`).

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
