# markdown-img-paste: design

Date: 2026-11-28. Status: approved in conversation (approach 1, v1 feature set).

Updates after approval (all implemented; see the README for the user-facing
description and `docs/spike-findings.md` for what was seen in Zed):

- Default `name` is `img-{seq}` (img-0001.png, continuing from the highest number
  in the folder) and default `saveTo` is `md-assets/{note}` (one folder per note).
- Remote images: see the addendum at the end of this file.
- Presets: each preset (built-in or from `presets`) is one code action
  `Paste image: <title>` that runs the paste with its overrides applied.
- Named images: "named from selection" and "named from heading" use the text as
  `{text}` in the file name (`namedTemplate`) and as alt text. They exist because a
  language server cannot show a text input in Zed.
- Link style: `align` (default `center`), `displayWidth` (px or %) and side
  `padding` write HTML; `align: null` gives plain `![]()`. Zed's preview does not
  draw HTML images.
- `linkPlacement` defaults to `ownLine`, and `padding` keeps one blank line above
  and below an image on its own line (existing blank lines count).
- `altText` defaults to `image`.
- The server logs to Zed's language server log (`window/logMessage`).
- File names from templates are confined to one path component, images of one
  paste never merge, and an edit is dropped when the note changed while the
  action was running.

## Intent

Zed's built-in image paste into Markdown saves `image.png` next to the note and
inserts `![](image.png)`. The name is fixed, the location is fixed, and there is
no control over size or format. This extension adds a paste action where name,
location, link placement, size, format and alt text are configurable.

## Goals

- A "Paste image from clipboard" action available in Markdown buffers in Zed.
- Configurable: file name template, save location, link placement and style,
  max size or scale, output format and quality, alt text, collision handling.
- Import image files, not just pixels: copied files from Finder or Explorer
  (clipboard file list, several allowed) and an image path under the cursor or
  selection ("Import image from path"). Same naming, size and format settings.
- Works on macOS first. Linux and Windows are not a goal for v1, but the code
  must not block them.

## Non-goals and anti-goals

- Replacing or intercepting Cmd+V. Zed extensions cannot do this.
- True drag and drop. The extension API has no drop events and the server never
  sees a drop. Copied-file paste and path import are the substitute. The spike
  checks what Zed itself does on a drop.
- Image editing beyond resize, re-encode and compress.
- Failing silently. Any error must surface to the user (LSP `window/showMessage`).
- Overwriting user files without the configured collision policy allowing it.

## Constraints

- Zed extensions are Rust compiled to WASM. They cannot read the clipboard or
  write files outside the sandbox, so the work is done by a native language
  server that the extension launches.
- The extension attaches the server to the `Markdown` language
  (`languages = ["Markdown"]`).
- Open-source ready: MIT license, and a license file inside the extension folder
  for Zed registry publishing.

## Approaches considered

1. **Rust server found on PATH (chosen).** One toolchain. User installs the
   server with `cargo install --path server`; the extension locates it with
   `worktree.which`. Trade-off: manual install step, server not bundled.
2. Rust server downloaded from GitHub releases. Best for other users, but needs
   a release pipeline and cross-platform builds. Deferred; the extension can
   add a download fallback later.
3. Node server via npm. Needs publishing, and clipboard images on macOS need
   shelling out to `osascript`.

## Design

```
zed/markdown-img-paste/
  extension.toml          manifest, registers the language server
  Cargo.toml, src/lib.rs  WASM extension: returns the server command
  server/                 native LSP server (Rust, own crate)
    src/main.rs           stdio LSP loop
    src/config.rs         settings parsing and defaults
    src/clipboard.rs      read image via arboard
    src/process.rs        resize, re-encode, compress (image crate)
    src/naming.rs         template tokens, slugify, collisions
    src/insert.rs         build the Markdown link and the text edit
  docs/design.md
  README.md, LICENSE
```

Flow: user triggers the code action "Paste image from clipboard" ->
server `executeCommand` -> read clipboard -> process -> write file -> send
`workspace/applyEdit` inserting the link.

Config is read from `lsp.markdown-img-paste.initialization_options` in Zed
settings (to be confirmed by the spike). Defaults match the table below.

| Option | Default | Values |
|--------|---------|--------|
| `name` | `img-{seq}` | tokens `{seq}` `{timestamp}` `{date}` `{note}` `{n}` `{hash}` `{text}` |
| `slugify` | `true` | bool |
| `onCollision` | `suffix` | `suffix`, `overwrite`, `skip` |
| `saveTo` | `md-assets/{note}` | `same`, subfolder, `{note}.assets`, project-root-relative, absolute |
| `linkPlacement` | `ownLine` | `cursor`, `ownLine`, `replaceSelection`, `endOfFile` |
| `linkPath` | `relative` | `relative`, `rootRelative` |
| `urlEncode` | `true` | bool |
| `maxWidth`, `maxHeight` | none | px |
| `scale` | `1.0` | 0.1 to 1.0 |
| `format` | `png` | `png`, `jpeg`, `webp` |
| `quality` | `85` | 1 to 100 (jpeg, webp) |
| `losslessCompress` | `false` | bool (png) |
| `altText` | `image` | template string (`{note}` `{file}` `{text}`) |
| `displayWidth` | none | px or percent; adds HTML `<img>` when set |
| `align` | `center` | `left` `right` `center` `top` `middle` `bottom` or `null`; HTML unless `null` |
| `padding` | `1,1,0,0` | blank lines top/bottom, pixels left/right |
| `presets`, `builtinPresets`, `namedTemplate` | built-ins, `true`, `{text}` | extra menu entries and the template of the named actions |

## Open risks (verify first with a throwaway spike)

1. Does Zed show code actions from an extension-provided server without a
   diagnostic at the cursor?
2. Can a keybinding trigger that action directly?
3. Does Zed pass `initialization_options` to extension servers as expected?
4. Does `workspace/applyEdit` work for the active buffer?
5. What happens when an image file is dropped onto a Markdown buffer in Zed
   (opens a tab, inserts a path, or nothing)? Can `arboard` read a clipboard
   file list on macOS?

If 1 or 2 fail, fallback: expose the action through the code-action menu only,
and document the keybinding limitation.

## Left to the builder

Crate choices for LSP (`lsp-server` or `tower-lsp`), WebP encoder, test layout,
CI workflow (fmt, clippy, test on macOS).

## Addendum: remote images (approved 2026-11-28)

Goal: keep a local copy of images that a note references by `http(s)` URL.

Three entry points, all reusing the existing pipeline (decode, resize,
re-encode, name template, save folder, collision rules):

1. **Download image from URL**: code action when the cursor or selection is on
   an image reference (`![](url)`, `<img src="url">`) or a bare URL that ends in
   an image extension. For a reference only the URL is replaced with the local
   link target, so alt text, titles and sizes are kept. A bare URL is replaced
   by a full link.
2. **Localize all remote images**: code action that does the same for every
   reference in the file. The same URL is fetched once. Failures do not stop the
   others; a message lists what failed.
3. **Paste a copied URL**: when the clipboard holds no files and no pixels but
   text that is one or more `http(s)` URLs (one per line), the paste action
   fetches them.

Non-goals: fetching automatically on open (it would send requests and rewrite a
note without being asked), SVG and other non-bitmap types, cookies or
credentials, proxies.

Safety rules (each has a test): only `http` and `https`; addresses are checked
in the DNS resolver that the connection uses, so redirects and DNS rebinding
cannot reach loopback, private, link-local (including cloud metadata),
CGNAT, multicast or unspecified addresses unless `remote.allowPrivateHosts` is
true; at most 5 redirects; body size cap; timeout; the bytes must decode as
png, jpeg, gif, bmp or webp.

New settings (object `remote`): `maxBytes` (default 20971520), `timeoutSeconds`
(default 15), `allowPrivateHosts` (default false).
