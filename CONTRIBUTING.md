# Contributing

Thanks for helping out.

## Getting started

1. Fork and clone the repo.
2. Create a branch from `main`: `git checkout -b feat/short-description`.
3. Make your change inside the relevant extension folder.
4. Run that extension's checks (see its README).
5. Open a pull request against `main`.

## Guidelines

- Keep changes scoped to one extension per pull request where possible.
- Add or update tests and docs with your change.
- Use [Conventional Commits](https://www.conventionalcommits.org/) for commit
  messages (`feat:`, `fix:`, `docs:`, `chore:`, `refactor:`, `test:`).
- Follow `.editorconfig`. Format and lint before pushing (for Rust:
  `cargo fmt` and `cargo clippy -- -D warnings`).
- By contributing you agree your work is licensed under the repo's MIT license.

## Extension-specific guides

- IntelliJ `bigdata-file-viewer`: build, test and release steps are in
  [intellij/bigdata-file-viewer/CLAUDE.md](intellij/bigdata-file-viewer/CLAUDE.md)
  and its [README](intellij/bigdata-file-viewer/README.md#build-test-run).

## Adding a new extension

- Single IDE: `<ide>/<extension-name>/`.
- Multiple IDEs: `<extension-name>/<ide>/` with shared code in
  `<extension-name>/core/`.
- Include a README, a build and test guide, and add a row to the table in the
  root README.

## Code of conduct

Participation is governed by [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
