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

Measured on Linux x86_64 with `pyperf` (`--processes 3 --values 5 --warmups 1 --loops 1`, 15 samples/bench, PTY 120×40, warm page cache; Vim run bare with `-u NONE -n -i NONE --noplugin`; Dream at defaults with Explorer sidebar enabled):

| Workload | Dream (`v0.3.4`) | Vim 9.1 (bare) | Notes |
|---|---:|---:|---|
| Empty startup / RSS | **1.03 ms / 3.92 MB** | 1.94 ms / 6.67 MB | **1.88× faster** startup; single **1.83 MB** binary (with `comp-lsp`) |
| Open 1 / 10 / 50 MB | **2.93 / 15.0** / 71.9 ms | 3.36 / 16.0 / 72.0 ms | Wins 1 & 10 MB, ties 50 MB |
| Open 100 MB / 1 GB (paged Piece-Table) | **1.28 / 1.36 ms** (**4.15 MB** RSS) | 143 / 1,440 ms (1,192 MB RSS) | **~1,060× faster** & **~287× less RAM** at 1 GB; `F5` unlocks OOM-safe editing |
| Typing 1,000 chars (1 / 100 MB) | 3.34 / 3.24 ms (**4.20 MB** RSS @100 MB) | **3.16 / 3.06 ms** (122.5 MB RSS) | Within **0.18 ms** of bare Vim at **1/29th** the RAM (`0` syscalls/char) |
| Scroll 100 pages (20 MB / 1M lines) | **2.88 ms, 1.84 KB out** | 6.53 ms, 84.57 KB out | **2.27× faster**, **46× less** terminal output, lower RSS |
| Search needle at EOF (10 / 100 MB / 1 GB) | **3.12 / 80.3 / 686 ms** (**8.76 MB** RSS) | 21.0 / 215 / 2,680 ms (1,192 MB RSS) | **3.9–6.7× faster**, **1/136th** the RAM at 1 GB |
| Save 1 / 10 / 50 MB (wall / writes) | **4.94 / 13.4 / 48.8 ms** (**1.0×** writes) | 5.35 / 22.0 / 93.8 ms (2.0× writes) | **1.6–1.9× faster** at 10–50 MB with **half** the disk writes (`51.2 MB` vs `102.4 MB`) |
| Crash-recovery journal (`DRMJRN03`) | **~289 B** delta / **1.0×** dirty-cap RSS | 36 KB swap (1 MB) | Zero-copy `Arc<[u8]>` chunked journaling up to multi-GiB files (`O_NOFOLLOW`, `0600`) |

> **Honest tradeoffs:** Dream wins on startup (`1.88×`), open 1/10/100 MB & 1 GB (up to `~1,060×`), scroll (`2.27×`, `46×` less output), search (`3.9–6.7×`), save 1–50 MB (`1.6–1.9×` at half the disk writes), and RAM at every file size (`3.92 MB` startup, `4.15 MB` on 1 GB vs Vim's `1,192 MB`). Bare Vim still edges 1,000-char burst typing by `~0.18 ms` and has no 256 MiB dirty-edit RAM ceiling on multi-GiB files (Dream enforces a 256 MiB dirty ceiling on `>64 MiB` Piece-Table files for OOM safety).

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
