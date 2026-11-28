# Spike findings (to be filled in from Zed)

Status: **not yet run.** These need the Zed UI. See "Manual checks" in the README.

| # | Question | Result |
|---|----------|--------|
| 1 | Do the code actions show in a Markdown buffer with no diagnostic? | pending |
| 2 | Can a keybinding run the action directly? Which snippet works? | pending |
| 3 | Do `initialization_options` reach the server? | pending |
| 4 | Does the applied edit land in the active buffer? | pending |
| 5 | What does Zed do when an image file is dropped on a Markdown buffer? | pending |

Already verified outside Zed: the server answers `codeAction` and
`executeCommand` over stdio and sends a correct `workspace/applyEdit`
(13 end-to-end tests), and `arboard` reads pixels and copied-file lists from the
real macOS clipboard.
