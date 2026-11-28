# Changelog

All notable changes to this extension are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed
- Images are centered by default (`align: "center"`, HTML). Use `"align": null` or the
  "Paste image: plain Markdown" action for a plain `![]()` image that Zed's preview shows.
- Default alt text is `image` (`![image](…)`) instead of empty. Set `altText` to `""` to get the old behaviour.
- Default `linkPlacement` is now `ownLine`: an image always goes on its own line.

### Added
- The server logs to Zed's language server log: startup and settings, each
  code-action request, and each command with its result.
- `padding` setting: by default one blank line above and below an image that sits
  on its own line, so it no longer touches the text above. Optional left and right
  margins in pixels.
- Preset actions (25% / 50% width, centered, float left / right) and user-defined
  `presets`; `align` and `displayWidth` (px or %) settings that write HTML.
- "Paste image named from selection" and "named from heading" actions, with the
  `{text}` token and `namedTemplate` setting.
- Default save folder is `md-assets/<note name>/`, one folder per note, each with
  its own counter, so it does not clash with other `assets` folders.
- Default file names are sequential: `img-0001.png`, `img-0002.png`, ... The
  `{seq}` token continues from the highest number already in the save folder.
- Remote images: "Download image from URL", "Localize all remote images", and
  pasting a copied URL. Guarded against internal addresses, with size, time and
  redirect limits (`remote` settings).
- "Paste image from clipboard" code action for Markdown, reading pixels or
  copied files from the clipboard.
- "Import image from path" code action for a selected or under-cursor path.
- Settings for file name template, save location, link placement and style,
  max size and scale, output format and quality, alt text and collision
  handling.
