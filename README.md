# ide-extensions

A collection of small IDE and editor extensions.

Each extension lives in `<ide>/<extension-name>/`. An extension that supports
several IDEs can live in its own top-level folder instead, with per-IDE
adapters inside it.

## Extensions

| IDE | Extension | Description |
|-----|-----------|-------------|
| Zed | [markdown-img-paste](zed/markdown-img-paste) | Paste clipboard images into Markdown with configurable name, location, size and format |
| IntelliJ | [bigdata-file-viewer](intellij/bigdata-file-viewer) | Open Parquet and Avro files as a read-only, sortable table, backed by a Rust sidecar |

## Layout

```
ide-extensions/
  <ide>/<extension-name>/      single-IDE extension
  <extension-name>/<ide>/     multi-IDE extension (shared core + adapters)
```

Each extension has its own README, build instructions and license notice.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Please report security issues as
described in [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE)
