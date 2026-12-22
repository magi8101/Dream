# `dream-sdk`

The single, curated, `#![forbid(unsafe_code)]`, zero-`cc` Rust SDK for building terminal editors, cross-platform GUI workbenches, and developer tools on top of the **Dream** editor core.

## Stable Public Modules & How Each Works

| Module | Feature Flag | What It Exposes & How It Works |
|---|---|---|
| `dream_sdk::prelude` | `default` | Everyday imports (`Kernel`, `DreamRuntime`, `BufferId`, `EditOp`, `TrustedCommand`, `RedrawCoalescer`, `TuiApp`, etc.) so you can build with a single `use dream_sdk::prelude::*;`. |
| `dream_sdk::kernel` | `core` / `workspace` / `extensibility` (default) | **Sync fast-path (UI thread, µs latency):** `Kernel`, generational handles, O(log N) / O(log P) `apply_edit`, `undo`/`redo`, `prev_char_boundary`/`next_char_boundary` (strict UTF-8/CRLF step helpers), zero-syscall `buffer_editability`/`buffer_rev`, `BufferInfo` (with `line_count_exact`), O(1) `snapshot_buffer`, workspace trust epochs, decorations, commands, and `KernelInbox`. |
| `dream_sdk::buffer` | `core` | `EditBuffer` (with `try_snapshot` / `try_raw_bytes` / `try_chunks` refusing `>64 MiB` disk-paged buffers explicitly), 4 KiB CoW `ByteRope`, lossless charsets, `LineIndex`, `MarkStore`, `DiskFingerprint`, and `buffer::recovery` (`DRMJRN03` delta journaling, `MAX_RECOVERY_JOURNAL_BYTES`, `PendingRecovery::partial_recovery`, and snapshot scanning). Internal storage (`PieceTree`, `PagedFile`) stays private. |
| `dream_sdk::platform` | `workspace` | Cross-OS `WorkspacePath` / `file://` URIs, `HostOs`/`HostArch`, `DreamDirs` + `ensure_private_dir`, `probe_display` (`DisplayState`), crash-atomic `atomic_write_bytes` / `atomic_write_chunks`, shared positional reads, `PlatformFs`/`MemoryFs`, and spawn-time-checked `TrustedCommand` (scoped tokens resolve canonical executable paths fresh per mint and block `PATH`/`LD_PRELOAD`/`DYLD_*` env injection; `TrustAuthority` stays private). |
| `dream_sdk::async_api` | `async` (default on native) | **Runtime-agnostic async GUI bridge:** two-lane `DreamRuntime` with a **reserved durable lane** (never `QueueFull`, drained on `shutdown()`/`Drop`) for `save_buffer_async` (supports both `<= 64 MiB` and `> 64 MiB` disk-paged buffers at flat ~4 MB RSS), `save_snapshot_async`, and `flush_journal_async`, plus a bounded coalescing lane for `open_file_async`, `search_buffer_async` (in-memory & `> 64 MiB` paged), `list_directory_async`, `check_disk_change_async`, and `RedrawCoalescer` (1 wakeup/frame max). Works with Rune, `smol`, `pollster`, `tokio`, or built-in `block_on`. |
| `dream_sdk::lsp` | `lsp` (default on native) | Trust-gated, OOM-safe background LSP client (`LspClient`, `LspComponent`, `LspError`) with bounded diagnostic streaming and 50 ms proactive revocation watchdog. |
| `dream_sdk::tui` | `tui` (default on native) | Embeddable headless TUI editor & explorer (`TuiApp`, `FolderExplorer`, `TreeRow`, `FocusPane`, `ViewMode`, `PromptState`, `render`, `sanitize_for_terminal`, `run_cli_with_config`). |
| `dream_sdk::readers` | `readers` (optional) | Pure-Rust, zero-`cc` document & data readers (`markdown`, `csv`, `data` for JSON/TOML/Hex on native + `wasm32`; `pdf` on native). For full GUI-agnostic IDE state (tabs, Explorer, Find, themes, syntax highlighting), pair `dream-sdk` with the peer `dream-workbench` crate. |

## Quick Start: Sync Fast-Path + Async GUI Bridge

```rust
use dream_sdk::prelude::*;

let mut kernel = Kernel::new();
let runtime = DreamRuntime::new(None);

let dir = tempfile::tempdir()?;
let path = dir.path().join("hello.txt");
std::fs::write(&path, "hello world\n")?;

// 1. Open off-thread (never blocks GUI frames), attach with zero double-read
let loaded = block_on(runtime.open_file_async(path.clone())?)?;
let id = loaded.attach(&mut kernel);

// 2. Edit synchronously on the UI thread (µs latency, zero syscalls)
kernel.apply_edit(id, EditOp::ReplaceBytes {
    range: 6..11,
    bytes: b"Dream".to_vec(),
})?;

// 3. Atomic save off-thread (detach-to-completion; never leaves a torn file)
let outcome = block_on(runtime.save_buffer_async(&mut kernel, id)?)?;
assert!(outcome.commit(&mut kernel)?);
assert_eq!(std::fs::read_to_string(&path)?, "hello Dream\n");
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Slim Mode (GUI / `wasm32`, No Terminal Dependencies)

```toml
[dependencies]
dream-sdk = { git = "https://github.com/magi8101/Dream", tag = "v0.5.6", default-features = false, features = ["core", "workspace", "extensibility", "async", "readers"] }
```

For `wasm32-unknown-unknown`:

```toml
[dependencies]
dream-sdk = { git = "https://github.com/magi8101/Dream", tag = "v0.5.6", default-features = false, features = ["core", "workspace", "extensibility", "readers"] }
```

## License

Licensed under the [MIT License](../../LICENSE).
