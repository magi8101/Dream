<p align="center">
  <img src="assets/logo.jpg" alt="Dream" width="420" />
</p>

# Dream

[![CI](https://github.com/magi8101/Dream/actions/workflows/ci.yml/badge.svg)](https://github.com/magi8101/Dream/actions/workflows/ci.yml)

**Dream** is an embeddable, pure-Rust (`#![forbid(unsafe_code)]`) editor core and microkernel that reimagines QEmacs's raw-byte editing model for modern cross-platform applications.

> **Stability:** `v0.3.x` — Core crates (`dream-platform`, `dream-buffer`, `dream-kernel`), `dream-tui` (with `--update` self-updater), and `comp-lsp` are tested and released with signed cross-platform binaries. See [CHANGELOG.md](CHANGELOG.md) and [Releases](https://github.com/magi8101/Dream/releases).

## Why In-Process?

Learning from [Xi-Editor's retrospective](https://raphlinus.github.io/xi/2020/06/27/xi-retrospective.html), Dream is intentionally designed as an **in-process library** rather than an async IPC daemon. The core runs synchronously on the host's main thread, while background workers (file watchers, search, LSP, etc.) deliver updates through an explicit thread-safe inbox. Zero serialization overhead or synchronization drift between the buffer core and the UI.

## Project Status

| Crate / Milestone | Scope | Status |
|---|---|---|
| `dream-platform` | Cross-OS paths/URIs (`\\?\` stripping), single-pass atomic chunked writes, `O_NOFOLLOW` append, shared positional reads, epoch-stamped revocable `TrustToken` / `TrustStatus` process launcher, `wasm32` `PlatformFs` | **Done** |
| `dream-buffer` | 4 KiB-paged CoW B-tree (`ByteRope`), streaming UTF-8 editability up to 64 MiB (opt-in up to 256 MiB), QEmacs-style disk-backed lazy `PagedFile` for `>256 MiB` / multi-GiB files (hard 4 MiB LRU page cache + 512 KiB bounded line index), legacy charset auto-detection, lossless line-level patching (`LF`/`CRLF`/`Mixed`), O(log N) UTF-8/UTF-16 line index, zero-copy streaming `find_bytes`, tracked marks, O(1) snapshots (`Arc::clone`), undo/redo tree, compact binary `DRMJRN02` edit journal + compaction + orphan cleanup, `proptest` & `criterion` benches | **Done** |
| `dream-kernel` | FFI-ready in-process microkernel (`core` / `workspace` / `extensibility` Cargo features), generational `u64` handles, multi-workspace trust epochs, atomic cross-file edits + verbatim decoration rollback, hardlink `(dev, ino)` alias detection, `ctime` save-hash & parent-dir symlink-swap TOCTOU guards, `KernelInbox`, edit-tracking decorations, `ServiceRegistry`, JSON golden contract, `wasm32` support | **Done** |
| `dream-tui` | Pure-Rust cross-OS terminal editor (`ratatui` + `crossterm`, 0 OSV advisories) built strictly on `dream-kernel`'s public API: bounded input coalescing, Folder Explorer (`@` symlink markers), Text/Hex views, `F5` `>64 MiB` edit opt-in, `--lsp` / `--lsp-arg` live LSP integration (`didOpen`/`didChange`/`didSave`, `E:<n> W:<n>`, dead-server detach), QEmacs-style bindings, `Ctrl+F` Find, `Ctrl+G` far-jump Goto, workspace-confined Save-As, escape sanitization, clean signal & PTY-EOF shutdown, crash-recovery prompts | **Done** |
| `comp-lsp` | Pure-Rust, `#![forbid(unsafe_code)]`, zero-`cc` background LSP component (`DreamComponent`): `TrustToken`-gated spawning + proactive 50 ms idle revocation watchdog, `Content-Length` JSON-RPC framing, bounded streaming `publishDiagnostics` parser (`~16 ms / 28 MB` on 100k floods), O(N) `LineOffsetIndex` UTF-16 surrogate-pair mapping, stale-version filtering, and off-thread diagnostics + `semanticTokens/full` delivery into `KernelInbox` | **Done** |
| `dream-ffi` | Separate C-ABI / PyO3 wrapper crate (isolating all FFI `unsafe` outside the core) | **Planned** |
| `dream-ui` & Rune Shell | Thin cross-OS Rune workbench shell (Linux, macOS, Windows) | **Next** |

## Core Design Principles

- **100% Safe, Pure Rust (`#![forbid(unsafe_code)]`):** Zero `unsafe` across all workspace crates, zero `mmap` (avoiding Windows `ERROR_USER_MAPPED_FILE` locks and Unix `SIGBUS`), and zero C/C++ build dependencies (`cc` is banned in CI).
- **Raw-Byte Safety:** Untouched lines keep their exact original bytes and line endings (`LF`, `CRLF`, or `Mixed`). Files that fail lossless round-trip or contain binary NULs open in Hex/read-only mode rather than silently corrupting into `U+FFFD`.
- **FFI-Ready Boundaries:** Opaque generational `u64` handles, owned byte slices, `#[non_exhaustive]` plain structs/errors, and an explicit ABI version query.
- **Explicit Complexity (`ByteRope` 4 KiB-Paged CoW B-Tree):**
  - Snapshot creation: **O(1)** (`Arc::clone` of root — ~10.8 ns on a 50 MiB buffer).
  - Mid-file insert / delete / undo / redo: **O(log N)** with structural sharing (~7.5 µs on a 50 MiB buffer).
  - Line/column & UTF-16 LSP coordinate lookups: **O(log N)** via cached per-node newline summaries (~4.0 µs on a 50 MiB buffer).
  - Streaming search (`find_bytes`), fused single-pass atomic saves + SHA-256 fingerprinting, and incremental crash-recovery journaling never flatten the rope into a contiguous allocation.

## Performance

### Core Microbenchmarks (`dream-buffer`, Criterion)

Measured with `cargo bench -p dream-buffer --bench buffer_bench -- --quick` (release profile, Linux x86_64):

| Operation | Buffer Size | Median Time | Complexity |
|---|---:|---:|---|
| Snapshot creation (`snapshot()`) | 80 KiB | **10.2 ns** | O(1) (`Arc::clone` of B-tree root) |
| Snapshot creation (`snapshot()`) | 50 MiB | **10.8 ns** | O(1) (`Arc::clone` of B-tree root) |
| Mid-file insert + undo (`commit_transaction` + `undo`) | 80 KiB | **5.04 µs** | O(log N) CoW structural sharing |
| Mid-file insert + undo (`commit_transaction` + `undo`) | 50 MiB | **7.54 µs** | O(log N) CoW structural sharing |
| UTF-16 LSP position roundtrip (`byte_to_utf16_pos` + `utf16_pos_to_byte`) | 80 KiB (2,000 lines) | **362 ns** | O(log N + line length) |
| UTF-16 LSP position roundtrip (`byte_to_utf16_pos` + `utf16_pos_to_byte`) | 50 MiB (1.1M+ lines) | **4.03 µs** | O(log N + line length) |
| Lossless CRLF line-level patch (`patch_edited_utf8`) | 80 KiB (2,000 lines) | **1.93 ms** | Preserves untouched lines' raw bytes & endings |

### End-to-End TUI Benchmarks (`dream-tui` vs bare Vim 9.1)

Measured on Linux x86_64 (4 vCPU / 8 GB, PTY 120×40, warm page cache, median of 3 runs; Vim run bare with `-u NONE -n -i NONE --noplugin` except swap test; Dream at defaults with Explorer sidebar enabled):

| Workload | Dream (`v0.2.4–0.2.5`) | Vim 9.1 (bare) | Notes |
|---|---:|---:|---|
| Empty startup / RSS | **2.7 ms / 3.8 MB** | **2.3 ms** / 6.6 MB | Single **1.69 MB** binary (with `comp-lsp`) vs 3.9 MB + 44 MB runtime |
| Open 300 MB / 500 MB / 1 GB (paged tier) | **3.1 / 3.2 / 3.0 ms** (**4.1 MB** RSS) | RSS **354 / 585 / 1,192 MB** | **~290× less RAM** at 1 GB; hard 4 MiB LRU page cache + 512 KiB line index |
| Scroll 100 pg on 300 MB / 500 MB / 1 GB | **4.8 / 5.1 / 4.4 ms** (**4.3 MB** RSS) | 229 / 460 / 1,159 ms (1,192 MB) | **~260× faster** at 1 GB (`1.85 KB` vs `254.7 KB` terminal output) |
| Search needle at EOF (300 MB / 500 MB / 1 GB) | **170 / 272 / 556 ms** (**4.6 MB** RSS) | 215 / 445 / 1,217 ms (1,192 MB) | **~2.2× faster** at 1 GB (`550 ms` vs `1,510 ms` CPU, **1/260th** the RAM) |
| Search needle at EOF (10 / 50 / 100 MB) | **14.5 / 24.9 / 37.7 ms** | 33.7 / 117.2 / 234.0 ms | **~6× faster** at 100 MB (`30 ms` vs `220 ms` CPU, `+0.0 MB` retained RSS) |
| Scroll 100 pages (20 MB / 1M lines) | **2.8 ms, 1.84 KB out** | 6.3 ms, 84.6 KB out | **~2.2× faster**, **46× less** terminal output, lower RSS |
| Scroll 100 pages (10 MB single-line, wrap on) | **15.7 ms** | >59,700 ms (timeout) | Dream opens single-line 10 MB 2× faster (`64.0` vs `131.4 ms`) |
| Batched typing (1,000 chars on 1–100 MB file) | **4.2–4.5 ms, 0.77 KB out** | **2.7 ms**, 1.15 KB out | Bounded input coalescing; flat latency up to 100 MB (`F5` opt-in >64 MiB) |
| Crash-recovery journal (`DRMJRN02` binary) | **372 B** (`+65 B` next) / **1.003×** paste | 36 KB swap (1 MB) | **~97× smaller** on typing bursts; `O_NOFOLLOW`, auto-compaction, orphan cleanup |
| Idle CPU (10 MB open) | **0%** (`14.2 MB` RSS) | **0%** (`18.4 MB` RSS) | Zero disk reads while idle; clean ~1 ms exit on PTY EOF/hangup |
| Save 50 MB (wall / disk / peak RSS) | 201.4 ms / **1.0×** / **55.3 MB** | **98.8 ms** / 2.0× / 64.7 MB | Fused single-pass atomic write + SHA-256; peak RSS = open RSS |
| Open 10 / 100 MB (in-memory rope) | 45.5 / 362.8 ms (`106.4 MB` RSS) | **15.1 / ~143 ms** (`~122 MB` RSS) | Vim opens ~2.6× faster; Dream uses ~16 MB less RAM |

> **Honest tradeoffs:** Dream wins on search speed (~6× in-memory, ~2.2× at 1 GB), RAM at every file size (up to ~290× less at 1 GB), `>256 MiB` / 1 GB open & scroll (~260× faster scroll at 1 GB), single-line pathological files, recovery disk writes (~97×), save write amplification (1.0× vs 2.0×), and binary footprint. Bare Vim is still faster on raw 10–100 MB open/save wall time and allows editing files beyond Dream's 256 MiB in-memory cap (Dream's `>256 MiB` paged tier is read-only for OOM safety).

## v1 Non-Goals

- **NG1. Executable Node.js `.vsix` extension host in v1** — v1 supports pure-Rust declarative `.vsix` assets from local files / Open VSX (color themes, icon packs, snippets, TextMate grammars, language configs) with zero Node.js; an opt-in out-of-process Node/Bun `vscode.*` sidecar is explicitly deferred to post-v1.
- **NG2. Embedded Chromium browser engine** — Preview uses Rune's native Markdown + Mermaid + math + structured HTML/XML renderer.
- **NG3. Unlimited dirty-RAM edits on multi-GB files in v1** — Files up to 64 MiB stream-validate and open directly editable; files `>64 MiB` (100 MiB – multi-GiB) open instantaneously in a QEmacs-style disk-backed Piece-Table tier (`4 MiB` LRU read cache, `512 KiB` line index) where `F5` unlocks OOM-safe editing capped at 256 MiB of dirty RAM with atomic streaming save and rebase.
- **NG4. Built-in Debug Adapter Protocol (DAP) UI in v1** — Component slots are reserved for post-v1.

## Building & Testing

Requires Rust `1.85+` (Edition 2024) for core crates and `1.88+` for `dream-tui`.

```bash
# Run the minimal TUI editor on any file or folder
cargo run --release -p dream-tui -- path/to/file

# Run all unit, property, crash-recovery, LSP, and headless TUI tests
cargo test --workspace --all-features

# Check wasm32-unknown-unknown compatibility for core crates
cargo check --target wasm32-unknown-unknown -p dream-platform -p dream-buffer -p dream-kernel

# Run Criterion benchmarks
cargo bench -p dream-buffer --bench buffer_bench
```
