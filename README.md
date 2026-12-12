<p align="center">
  <img src="assets/logo.jpg" alt="Dream" width="420" />
</p>

# Dream

[![CI](https://github.com/magi8101/Dream/actions/workflows/ci.yml/badge.svg)](https://github.com/magi8101/Dream/actions/workflows/ci.yml)

**Dream** is an embeddable, pure-Rust (`#![forbid(unsafe_code)]`) editor core and microkernel that reimagines QEmacs's raw-byte editing model for modern cross-platform applications.

> **Stability:** Pre-`0.1` — APIs are actively evolving and breaking changes are expected until `v0.1.0`.

## Why In-Process?

Learning from [Xi-Editor's retrospective](https://raphlinus.github.io/xi/2020/06/27/xi-retrospective.html), Dream is intentionally designed as an **in-process library** rather than an async IPC daemon. The core runs synchronously on the host's main thread, while background workers (file watchers, search, LSP, etc.) deliver updates through an explicit thread-safe inbox. Zero serialization overhead or synchronization drift between the buffer core and the UI.

## Project Status

| Crate / Milestone | Scope | Status |
|---|---|---|
| `dream-platform` | Cross-OS paths/URIs (`\\?\` stripping), atomic writes, shared positional reads, `TrustToken` process launcher, `wasm32` `PlatformFs` | **Done** |
| `dream-buffer` | 4 KiB-paged CoW B-tree (`ByteRope`), encoding auto-detection, lossless line-level patching (`LF`/`CRLF`/`Mixed`), O(log N) UTF-8/UTF-16 line index, tracked marks, O(1) snapshot creation (`Arc::clone` of root), undo/redo tree, checksummed crash-recovery snapshots, `proptest` & `criterion` benches | **Done** |
| `dream-kernel` | FFI-ready in-process microkernel (`core` / `workspace` / `extensibility` Cargo features), generational `u64` handles, `TrustToken`, cross-file edit groups, `KernelInbox`, semantic decorations, `ServiceRegistry`, JSON golden contract, `wasm32` support | **Done** |
| `dream-tui` | Minimal cross-OS terminal editor (`ratatui` + `crossterm`) built strictly on `dream-kernel`'s public API (edit, undo/redo, atomic save, Hex view, external disk-change prompt, crash-recovery prompt) | **Done** |
| `dream-ffi` | Separate C-ABI / PyO3 wrapper crate (isolating all FFI `unsafe` outside the core) | **Planned** |
| `dream-ui` & Rune Shell | Thin cross-OS Rune workbench shell (Linux, macOS, Windows) | **Planned** |

## Core Design Principles

- **100% Safe, Pure Rust (`#![forbid(unsafe_code)]`):** Zero `unsafe` in core crates, zero `mmap` (avoiding Windows `ERROR_USER_MAPPED_FILE` locks and Unix `SIGBUS`), and zero C/C++ build dependencies (`cc` is banned in CI).
- **Raw-Byte Safety:** Untouched lines keep their exact original bytes and line endings (`LF`, `CRLF`, or `Mixed`). Files that fail lossless round-trip or contain binary NULs are flagged rather than silently corrupted into `U+FFFD`.
- **FFI-Ready Boundaries:** Opaque generational `u64` handles, owned byte slices, `#[non_exhaustive]` plain structs/errors, and an explicit ABI version query.
- **Explicit Complexity (`ByteRope` 4 KiB-Paged CoW B-Tree):**
  - Snapshot creation: **O(1)** (`Arc::clone` of root — ~10.8 ns on a 50 MiB buffer).
  - Mid-file insert / delete / undo / redo: **O(log N)** with structural sharing (~7.5 µs on a 50 MiB buffer).
  - Line/column & UTF-16 LSP coordinate lookups: **O(log N)** via cached per-node newline summaries (~4.0 µs on a 50 MiB buffer).
  - Atomic saves, SHA-256 fingerprinting, and crash-recovery snapshots stream 4 KiB leaf chunks in **O(N)** time without flattening the rope into a contiguous allocation.

## Performance

Measured with Criterion (`cargo bench -p dream-buffer --bench buffer_bench -- --quick`, release profile, Linux x86_64):

| Operation | Buffer Size | Median Time | Complexity |
|---|---:|---:|---|
| Snapshot creation (`snapshot()`) | 80 KiB | **10.2 ns** | O(1) (`Arc::clone` of B-tree root) |
| Snapshot creation (`snapshot()`) | 50 MiB | **10.8 ns** | O(1) (`Arc::clone` of B-tree root) |
| Mid-file insert + undo (`commit_transaction` + `undo`) | 80 KiB | **5.04 µs** | O(log N) CoW structural sharing |
| Mid-file insert + undo (`commit_transaction` + `undo`) | 50 MiB | **7.54 µs** | O(log N) CoW structural sharing |
| UTF-16 LSP position roundtrip (`byte_to_utf16_pos` + `utf16_pos_to_byte`) | 80 KiB (2,000 lines) | **362 ns** | O(log N + line length) |
| UTF-16 LSP position roundtrip (`byte_to_utf16_pos` + `utf16_pos_to_byte`) | 50 MiB (1.1M+ lines) | **4.03 µs** | O(log N + line length) |
| Lossless CRLF line-level patch (`patch_edited_utf8`) | 80 KiB (2,000 lines) | **1.93 ms** | Preserves untouched lines' raw bytes & endings |

## v1 Non-Goals

- **NG1. Executable Node.js `.vsix` extension host in v1** — v1 supports pure-Rust declarative `.vsix` assets from local files / Open VSX (color themes, icon packs, snippets, TextMate grammars, language configs) with zero Node.js; an opt-in out-of-process Node/Bun `vscode.*` sidecar is explicitly deferred to post-v1.
- **NG2. Embedded Chromium browser engine** — Preview uses Rune's native Markdown + Mermaid + math + structured HTML/XML renderer.
- **NG3. Editable multi-GB files in v1** — Very large files open in a read-only positional-read pager with streaming search.
- **NG4. Built-in Debug Adapter Protocol (DAP) UI in v1** — Component slots are reserved for post-v1.

## Building & Testing

Requires Rust `1.85+` (Edition 2024) for core crates and `1.88+` for `dream-tui`.

```bash
# Run the minimal TUI editor on any file
cargo run -p dream-tui -- path/to/file

# Run all unit, property, crash-recovery, and headless TUI tests
cargo test --workspace

# Check wasm32-unknown-unknown compatibility for core crates
cargo check --target wasm32-unknown-unknown -p dream-platform -p dream-buffer

# Run Criterion benchmarks
cargo bench -p dream-buffer --bench buffer_bench
```
