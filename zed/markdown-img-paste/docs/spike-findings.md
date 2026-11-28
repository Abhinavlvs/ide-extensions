# Findings from trying it in Zed

Zed 1.30 on macOS, 2026-11-28.

| # | Question | Result |
|---|----------|--------|
| 1 | Do the code actions show in a Markdown buffer with no diagnostic? | **Yes.** They are in the code-actions menu and the thunder icon shows when the cursor is at the end of a text line. |
| 2 | Can a keybinding run the action directly? | **No, only open the menu.** The docs list no argument to pick an action. `editor::ToggleCodeActions` bound to a key (we used `cmd-alt-v`, context `Editor`) opens the list on any line; you then pick the action. Right-click, **Show Code Actions**, does the same. |
| 3 | Do `initialization_options` reach the server? | **Not confirmed.** The server logs a `started` line with the format, placement and preset count it loaded; with no user settings that shows the defaults. Check it after setting something. |
| 4 | Does the applied edit land in the active buffer? | **Yes.** The link is inserted and the file is written. |
| 5 | What does Zed do when an image file is dropped on a Markdown buffer? | **Not tested.** |

Other observations:

- Zed asks the server for code actions on an empty line (`codeAction … 7:0`) and
  gets a non-empty answer, but does not draw the thunder icon there. The key and
  the right-click entry still open the list.
- Zed's Markdown preview does not draw HTML `<img>` tags, so centered, aligned,
  sized and side-padded images are not visible there. They render on GitHub.
- A language server cannot show a text input in Zed, so "name the image" works by
  selecting text (or using the heading above) first.
- The right-click menu cannot be extended by extensions. Its **Show Code Actions**
  entry is Zed's own and opens our list.
- Rebuilding a dev extension stops its language server; restart it with
  `editor: restart language server`.
- Verified outside Zed: the server answers `codeAction` and `executeCommand` over
  stdio and sends a correct `workspace/applyEdit` (end-to-end tests), and `arboard`
  reads pixels and copied-file lists from the real macOS clipboard.
