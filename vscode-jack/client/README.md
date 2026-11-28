# LSP Client

This folder contains the first Jack VSCode language client.

The current client is intentionally dependency-free. It starts the Python language
server with:

```bash
python3 -m jack.lsp_server
```

The server publishes project-aware parse, comptime and semantic diagnostics, and
provides document symbols, hover, cross-file definitions and references,
completion, rename, semantic highlighting, signature help and quick fixes. See
the extension README for details.
