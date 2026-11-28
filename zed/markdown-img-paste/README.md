# Markdown Image Paste (Zed)

Paste clipboard images, image files and remote images into Markdown from Zed,
with control over the file name, where it is saved, how it is linked, and its
size, format, alignment and padding.

Zed already saves a pasted image as `image.png` next to the note. This extension
adds its own actions with configurable behaviour. It does not replace `cmd-V`:
Zed extensions cannot intercept paste, so you run the actions from the
code-actions menu.

## Quick start

1. Install the server so it is on your `PATH` (needs Rust via `rustup`):

   ```sh
   cargo install --path server
   ```

2. In Zed run `zed: install dev extension` and choose this folder
   (`zed/markdown-img-paste`). Start Zed from a terminal (`zed .`) so it sees
   `~/.cargo/bin`.
3. Open a saved `.md` file and copy an image (a screenshot, or a file in Finder).
4. Open the code-actions menu and choose **Paste image from clipboard**:
   - right-click, then **Show Code Actions**, or
   - press a key bound to `editor::ToggleCodeActions`. Zed's default is shown in
     that menu entry, and you can add your own (see [Keybinding](#keybinding)).

The image is saved to `md-assets/<note name>/img-0001.png` next to the note and a
centered image is inserted on its own line, with a blank line above and below.

## Actions

All of these appear in the code-actions menu in Markdown files.

**Pasting**

| Action | What it does |
|--------|--------------|
| Paste image from clipboard | Saves the clipboard image. If the clipboard holds copied files (Finder, Explorer), every image file is imported, one link each. If it holds only `http(s)` URLs (one per line), they are downloaded. |
| Paste image: 25% width, 50% width, centered, float left, float right, plain Markdown | Presets. Each writes the link in a different style. See [Presets](#presets-and-alignment). `plain Markdown` writes `![image](…)`, which Zed's preview shows. Add your own with the `presets` setting. |
| Paste image named from selection | Select some text first. It becomes the file name and the alt text (`Feed Publishing` gives `feed-publishing.png`). The link replaces the selection. Zed gives language servers no text box, so selecting the text is how you name an image. |
| Paste image named from heading | Names the image after the nearest `#` heading above the cursor. |

**Files and the web**

| Action | What it does |
|--------|--------------|
| Import image from path | Shown when the selection, or the path under the cursor, names an image file. The file is copied (the original is kept) and the path text is replaced by the link. In Zed, the project panel's "Copy Path" followed by a paste gives you a path. |
| Download image from URL | Shown when the cursor or selection is on a remote image: `![](https://…)`, `<img src="https://…">`, or a bare `https://…` URL that ends in an image extension. For `![alt](url "title")` and `<img>` only the URL is replaced, so alt text, titles and sizes are kept. A bare URL becomes a full link. |
| Localize all remote images | Does the same for every remote image in the file. The same URL is downloaded once. If some fail, the others are still localized and a message lists what failed. |

Nothing is downloaded unless you run a download action or paste copied URLs.
Opening a note never makes a network request.

True drag and drop is not available to extensions. Copy the file and paste, or
paste its path and use **Import image from path**.

## What gets written

Defaults:

- **File:** `md-assets/<note name>/img-0001.png`. Each note has its own folder and
  its own counter. The number continues from the highest one already in the
  folder, whatever the file type, so it never reuses or reorders (`0022` is
  followed by `0023`).
- **Link:** a centered HTML image,
  `<p align="center"><img src="md-assets/note/img-0001.png" alt="image"></p>`.
- **Position:** always on its own line. A sentence is split at the cursor if
  needed. One blank line is kept above and below, never doubled.

**Zed's preview does not draw HTML images.** Centered, aligned, sized and
side-padded images are HTML, so they show on GitHub but not in Zed's Markdown
preview. For an image you want to see in Zed's preview, use **Paste image: plain
Markdown**, or set `"align": null` to make plain `![image](…)` the default.

## Settings

Add to Zed `settings.json` (open it with `zed: open settings`):

```json
{
  "lsp": {
    "markdown-img-paste": {
      "initialization_options": {
        "saveTo": "images/{note}",
        "maxWidth": 1200,
        "format": "webp",
        "quality": 80,
        "align": null
      }
    }
  }
}
```

An invalid value shows an error message and the defaults are used. Settings are
read when the server starts, so run `editor: restart language server` after
changing them.

| Option | Default | Values |
|--------|---------|--------|
| `name` | `img-{seq}` | Tokens: `{seq}` (next number in the save folder, 4 digits; 5 from 10000), `{timestamp}` (`20261128-142501`), `{date}` (`2026-11-28`), `{note}` (note file name without extension), `{n}` (1-based position within one paste), `{hash}` (first 8 hex chars of the content hash), `{text}` (selection or heading, named actions only). Unknown tokens stay literal. The result is always a single file name: `/`, `\` and leading dots are replaced. |
| `slugify` | `true` | Lowercase the name and replace runs of other characters with `-`. |
| `onCollision` | `suffix` | `suffix` (`name-1.png`), `overwrite`, `skip` (reuse the existing file). Images of one paste never merge or overwrite each other. |
| `saveTo` | `md-assets/{note}` | A folder relative to the note. `{note}` is the note's name without extension. Also `same` (the note's folder), `{note}.assets`, `@/dir` (relative to the project root), or an absolute path. |
| `linkPlacement` | `ownLine` | `ownLine`: always on its own line. `cursor`: inline at the cursor, for small images inside a sentence. `replaceSelection`, `endOfFile`. |
| `linkPath` | `relative` | `relative` or `rootRelative` (leading `/` from the project root). |
| `urlEncode` | `true` | Percent-encode spaces and non-ASCII characters in the link. |
| `maxWidth`, `maxHeight` | none | Pixels. Images are only ever shrunk, keeping the aspect ratio. |
| `scale` | `1.0` | `0.1` to `1.0`, applied before `maxWidth` and `maxHeight`. |
| `format` | `png` | `png`, `jpeg`, `webp`. JPEG flattens transparency onto white. WebP is limited to 16383 px per side. |
| `quality` | `85` | `1` to `100`, for `jpeg` and `webp`. |
| `losslessCompress` | `false` | Optimise PNG output (slower). |
| `altText` | `image` | Template with `{note}`, `{file}` and `{text}`. `""` gives empty alt text. The named actions use the selection or heading as alt text unless you set a custom template. |
| `align` | `center` | `center`, `left`, `right`, `top`, `middle`, `bottom`, or `null` for plain `![](…)`. Anything but `null` writes HTML. |
| `displayWidth` | none | `400`, `"400px"` or `"50%"`: how large the image is shown (the file is unchanged). Writes HTML. |
| `padding` | `{"top": 1, "bottom": 1, "left": 0, "right": 0}` | `top` and `bottom` are blank lines (0 to 20) between the image and neighbouring text; existing blank lines count. `left` and `right` are pixels (0 to 1000) and write inline `style` margins. A number sets `top` and `bottom` only. An image pasted inline (`linkPlacement: cursor`) in the middle of a sentence is not padded. |
| `presets`, `builtinPresets`, `namedTemplate` | see below | Extra menu entries, whether to keep the built-in ones, and the name template of the two named actions. |
| `remote` | see below | `maxBytes` (20971520), `timeoutSeconds` (15), `allowPrivateHosts` (`false`). |

Importing a GIF or other supported file re-encodes it to the configured format;
animated GIFs keep only the first frame.

### Presets and alignment

`align`, `displayWidth` and side `padding` need HTML, because Markdown has no
alignment: `<img src=… alt=… width="50%" align="left">`, or
`<p align="center"><img …></p>` for `center`. GitHub renders these. Side padding
uses inline `style` margins, which GitHub removes, so use it only where your
renderer keeps them.

`align` values: `left`, `right` (text wraps around the image), `center`, and
`top`, `middle`, `bottom` (how the image lines up with the text next to it).
`displayWidth` only changes how large the image is shown; to make the saved file
smaller use `maxWidth`, `maxHeight` or `scale`.

Every preset becomes a menu entry `Paste image: <title>`. A preset can use any
setting from the table except `presets`, `builtinPresets`, `namedTemplate` and
`remote`:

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

`namedTemplate` is the file name template of the two named actions. Use
`{text}-{seq}` to number them. A name that already exists gets `-1`, `-2`.

### Remote downloads: limits

- Only `http` and `https`. At most 5 redirects, no cookies or credentials, no
  proxy support.
- Addresses are checked where the connection is made, so redirects and DNS
  tricks cannot reach loopback, private (10/8, 172.16/12, 192.168/16),
  link-local (including 169.254.169.254), CGNAT, multicast or unspecified
  addresses. Set `remote.allowPrivateHosts` to `true` only if you need an
  internal server.
- The body must decode as png, jpeg, gif, bmp or webp. SVG and HTML pages are
  rejected.
- Downloads are re-encoded with your `format`, `maxWidth` and `scale` settings.
- Images over 32768 px per side, or needing more than about 256 MiB to decode,
  are refused (this also applies to imported files).
- Only bare URLs and image references are touched. Links such as
  `[text](https://…/x.png)`, `<a href=…>`, `[ref]: url` definitions and anything
  inside fenced code blocks are left alone.
- If you edit the note while an action is running, nothing is inserted and a
  message asks you to run it again. Files already saved stay in the save folder.

## Keybinding

An extension cannot bind keys, but you can open the menu from a key. In
`~/.config/zed/keymap.json`:

```json
[
  {
    "context": "Editor",
    "bindings": { "cmd-alt-v": "editor::ToggleCodeActions" }
  }
]
```

Zed has no way to run one specific code action from a key, so this opens the menu
and you pick the action. Check that your key is free in `zed: open keymap`
(search by keystroke).

## Status in Zed

Checked in Zed 1.30 on macOS:

- The actions appear in Markdown buffers and run; the resulting link is inserted
  in the buffer and the file is written. ✔
- `editor::ToggleCodeActions` bound to a key opens the list on any line. ✔
- Right-click, then **Show Code Actions** opens the list. ✔
- Zed asks the server for actions on empty lines too, but does not show its
  thunder icon there. The key and the right-click entry still work.
- Zed's Markdown preview does not draw HTML images (see above).

Not confirmed yet: that your own `initialization_options` reach the server (the
log's `started` line shows what was loaded, see below), drag and drop of a file
onto the buffer, and Linux or Windows.

## Troubleshooting

Open `dev: open language server logs` and pick **Markdown Image Paste**. The
server writes there:

```
markdown-img-paste: started; folders: ["/Users/me/notes"]; format png, placement OwnLine, presets 6
markdown-img-paste: codeAction at C03.md 12:0: offered 8 actions
markdown-img-paste: markdown-img-paste.paste: 1 edit(s), 0 warning(s)
markdown-img-paste: markdown-img-paste.paste: failed: no image on the clipboard
```

- **No `started` line:** the server is not running. Run `editor: restart language
  server`, or reopen the file. Rebuilding the extension also stops the server.
  You only need to rebuild when `src/lib.rs` changes; after changing the server,
  run `cargo install --path server` and restart the language server.
- **"markdown-img-paste-server was not found":** Zed did not see `~/.cargo/bin`.
  Start Zed from a terminal with `zed .`.
- **Your settings are ignored:** check the `started` line shows the format and
  placement you set. Invalid values are logged and the defaults are used.
- **The image is not visible in Zed's preview:** it is probably HTML. Use **Paste
  image: plain Markdown**.
- **A link shows as `[](…)` without `!`:** it is a link, not an image. The server
  always writes `![`; if you see this, send the saved line with an issue.

## Develop

```sh
cd server
cargo fmt --check
cargo clippy --all-targets --features test-clipboard -- -D warnings
cargo test --features test-clipboard   # unit tests and the stdio end-to-end tests

cd ..
cargo build --release --target wasm32-wasip2   # the extension itself
```

Layout and design: [docs/design.md](docs/design.md). Plans:
[docs/plans](docs/plans). Findings from trying it in Zed:
[docs/spike-findings.md](docs/spike-findings.md).

## Limits

- macOS is the tested platform. The code has no macOS-specific parts outside the
  clipboard crate, but Linux and Windows are untested.
- The server is not bundled: you install it with `cargo install`.
- `repository` is not set in `extension.toml`. Set it before publishing to the
  Zed extension registry.

## License

[MIT](LICENSE)
