# `comp-lsp`

Pure-Rust, `#![forbid(unsafe_code)]`, zero-`cc` Language Server Protocol (LSP) background component for the **Dream** editor microkernel.

## Stable Public APIs

- `LspComponent` — implements `dream_kernel::DreamComponent` so an LSP server registers cleanly with its own isolated `ComponentId`.
- `LspClient::spawn(&trust_token, program, args, component_id, inbox)` — spawns an external LSP server subprocess strictly via `dream_platform::trusted_background_command` (`TrustedCommand`), runs `initialize` + `initialized`, and starts:
  - A resilient `Content-Length` JSON-RPC reader thread with a bounded streaming `publishDiagnostics` parser (capped at `MAX_LSP_DIAGNOSTICS = 10_000` before UTF-16 mapping to prevent diagnostic-flood OOM/DoS).
  - A 50 ms proactive idle revocation watchdog that kills the server immediately when workspace trust is revoked (`TrustStatus::is_active() == false`).
- `did_open(path, language_id, buffer_id, snapshot)` — registers the document and sends `textDocument/didOpen` with a normalized `file://` URI.
- `did_change_full(uri, snapshot)` — sends updated document contents (`textDocument/didChange`) and filters stale-revision diagnostics automatically.
- `did_save(uri)` — sends `textDocument/didSave`.
- `request_semantic_tokens(uri, buffer_id, rev)` — requests `textDocument/semanticTokens/full` (capped at `MAX_LSP_SEMANTIC_TOKENS = 10_000`) and delivers mapped decorations into `KernelInbox`.
- `shutdown()` — cleanly shuts down the LSP server and joins worker threads (also invoked on `Drop`).

## How It Works

All JSON-RPC framing, UTF-16 surrogate-pair offset mapping (`LineOffsetIndex`), and diagnostic parsing run off the UI thread. Validated `DecorationItem`s are pushed into `KernelInbox` tagged with `LspComponent`'s `ComponentId` and the buffer's `BufferRev`, so stale diagnostics are dropped automatically and unloading/revoking never leaves orphaned squiggles.

## License

Licensed under the [MIT License](../../LICENSE).
