<p align="center">
  <img src="assets/logo.jpg" alt="Dream" width="420" />
</p>

# Dream

[![CI](https://github.com/magi8101/Dream/actions/workflows/ci.yml/badge.svg)](https://github.com/magi8101/Dream/actions/workflows/ci.yml)

**Dream** is an embeddable, pure-Rust (`#![forbid(unsafe_code)]`) editor core and microkernel that reimagines QEmacs's raw-byte editing model for modern cross-platform applications.

> **Latest:** `v0.5.7` — **One unified `dream` binary** shipping **both** the native GPUI Desktop IDE (native pure-Rust Mermaid diagrams for `.mmd`/`.mermaid` & Markdown blocks, upgraded GitHub Markdown with Shields.io badge pills, callouts, syntax-highlighted code blocks & Outline/TOC, `Ctrl+,` Settings UI + `settings.toml`, workspace-scoped LSP + VS Code-style Problems panel & wavy squiggles, `Alt+Z` Word Wrap & cached Overview Ruler, cross-OS `"Open with Dream"` desktop integration via `dream --install-desktop`, zero-dep Git branch status pill, `O(viewport)` 13-language syntax highlighting, GUI `DRMJRN03` crash recovery, real cross-OS PTY & split terminals via `Ctrl+\`` / `Ctrl+Shift+5`, side-by-side Split Editor via `Ctrl+\`, pure-Rust CSV/PDF/JSON/TOML/Hex/Image readers, and `Ctrl+Shift+F` Workspace Search) **and** the full embedded `dream-tui` terminal editor (`dream -nw` / `dream --tui`, with automatic socket-verified headless/SSH TUI fallback on Linux/Unix).
>
> **Docs & Live WebAssembly Kernel Demo:** [magi8101.github.io/Dream](https://magi8101.github.io/Dream/) · **Prebuilt Binaries:** [GitHub Releases](https://github.com/magi8101/Dream/releases) · **Changes:** [CHANGELOG.md](CHANGELOG.md)

## Quick Install

Zero `sudo` / zero Admin required — verifies SHA-256 against `SHA256SUMS.txt` and adds `dream` to your `PATH` automatically:

```bash
# Linux & macOS (bash, zsh, fish, sh — plus Linux .desktop launcher)
curl -fsSL https://magi8101.github.io/Dream/install.sh | sh
```

```powershell
# Windows x64 (PowerShell, CMD & Windows Terminal)
irm https://magi8101.github.io/Dream/install.ps1 | iex
```

Update the entire unified binary (Desktop IDE + embedded TUI) anytime with `dream --update`.

## Why In-Process?

Learning from [Xi-Editor's retrospective](https://raphlinus.github.io/xi/2020/06/27/xi-retrospective.html), Dream is intentionally designed as an **in-process library** rather than an async IPC daemon. The core runs synchronously on the host's main thread, while background workers (file watchers, search, LSP, etc.) deliver updates through an explicit thread-safe inbox. Zero serialization overhead or synchronization drift between the buffer core and the UI.

## Project Status

| Crate / Milestone | Scope | Status |
|---|---|---|
| `dream-platform` | Cross-OS paths/URIs (`\\?\` stripping), single-pass atomic chunked writes, `O_NOFOLLOW` append, shared positional reads, epoch-stamped revocable `TrustToken` / `TrustStatus` process launcher, `wasm32` `PlatformFs` | **Done** |
| `dream-buffer` | 4 KiB-paged CoW B-tree (`ByteRope`), streaming UTF-8 editability up to 64 MiB (opt-in up to 256 MiB), QEmacs-style disk-backed lazy `PagedFile` for `>256 MiB` / multi-GiB files (hard 4 MiB LRU page cache + 512 KiB bounded line index), legacy charset auto-detection, lossless line-level patching (`LF`/`CRLF`/`Mixed`), O(log N) UTF-8/UTF-16 line index, zero-copy streaming `find_bytes`, tracked marks, O(1) snapshots (`Arc::clone`), undo/redo tree, compact binary `DRMJRN02` edit journal + compaction + orphan cleanup, `proptest` & `criterion` benches | **Done** |
| `dream-kernel` | Embeddable in-process microkernel (`core` / `workspace` / `extensibility` Cargo features), generational `u64` handles, multi-workspace trust epochs, atomic cross-file edits + verbatim decoration rollback, hardlink `(dev, ino)` alias detection, `ctime` save-hash & parent-dir symlink-swap TOCTOU guards, `KernelInbox`, edit-tracking decorations, `ServiceRegistry`, JSON golden contract, `wasm32` support | **Done** |
| `dream-tui` | Pure-Rust cross-OS terminal editor (`ratatui` + `crossterm`, 0 OSV advisories) built strictly on `dream-kernel`'s public API: bounded input coalescing, Folder Explorer (`@` symlink markers), Text/Hex views, `F5` `>64 MiB` edit opt-in, `--lsp` / `--lsp-arg` live LSP integration (`didOpen`/`didChange`/`didSave`, `E:<n> W:<n>`, dead-server detach), QEmacs-style bindings, `Ctrl+F` Find, `Ctrl+G` far-jump Goto, workspace-confined Save-As, escape sanitization, clean signal & PTY-EOF shutdown, crash-recovery prompts | **Done** |
| `comp-lsp` | Pure-Rust, `#![forbid(unsafe_code)]`, zero-`cc` background LSP component (`DreamComponent`): `TrustToken`-gated spawning + proactive 50 ms idle revocation watchdog, `Content-Length` JSON-RPC framing, bounded streaming `publishDiagnostics` parser (`~16 ms / 28 MB` on 100k floods), O(N) `LineOffsetIndex` UTF-16 surrogate-pair mapping, stale-version filtering, and off-thread diagnostics + `semanticTokens/full` delivery into `KernelInbox` | **Done** |
| `dream-sdk` | Unified pure-Rust facade crate (`#![forbid(unsafe_code)]`, sync fast-path + runtime-agnostic async GUI bridge, optional `readers` feature, default TUI & CLI runner + LSP re-exports, runnable Rustdoc examples) | **Done (`v0.5.5`)** |
| `dream-workbench` & `comp-{markdown,csv,pdf,data}` | Pure-Rust, zero-`cc`, `#![forbid(unsafe_code)]` GUI-agnostic IDE workbench (`O(viewport)` 13-language syntax highlighting, `DRMJRN03` durable crash recovery, recent files) + library-backed Markdown (`pulldown-cmark`), streaming CSV (`csv`), PDF (`lopdf`), and JSON/TOML/Hex readers | **Done (`v0.5.5`)** |
| `dream-ui` (`dream` unified binary) | Cross-OS unified binary (`GPUI 0.3.0` + embedded `dream-tui`, Linux Wayland+X11 / macOS / Windows) with VS Code Modern UI & Codicon SVGs, syntax highlighting, Welcome screen, GUI crash recovery banner, real cross-OS PTY & split terminals (`portable-pty` + `vt100`), side-by-side Split Editor (`Ctrl+\`), live split readers, `-nw`/`--tui` terminal mode, and socket-verified headless SSH auto-fallback | **Done (`v0.5.5`)** |
| `comp-boa` & `comp-vscode` | Sealed Boa JS sandbox + declarative `.vsix` / TextMate syntax highlighting / sandboxed `vscode.*` compat | Planned (`v0.6.0+`) |

## Core Design Principles

- **100% Safe Dream Workspace Crates (`#![forbid(unsafe_code)]`):** Zero `unsafe` in any Dream workspace crate, zero `mmap` (avoiding Windows `ERROR_USER_MAPPED_FILE` locks and Unix `SIGBUS`), and zero C/C++ build dependencies (`cc` is banned in CI). Third-party Rust dependencies (e.g. `std`, OS syscall wrappers, or optional JS/GPU runtimes) may use `unsafe` internally.
- **Raw-Byte Safety:** Untouched lines keep their exact original bytes and line endings (`LF`, `CRLF`, or `Mixed`). Files that fail lossless round-trip or contain binary NULs open in Hex/read-only mode rather than silently corrupting into `U+FFFD`.
- **Clean Embedder Boundaries:** Opaque generational `u64` handles, owned byte slices, `#[non_exhaustive]` plain structs/errors, and an explicit API version query.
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

| Workload | Dream (`v0.3.5`) | Vim 9.1 (bare) | Notes |
|---|---:|---:|---|
| Empty startup / RSS | **1.02 ms / 3.86 MB** | 1.93 ms / 6.69 MB | **1.89× faster** startup; single **1.84 MB** binary (with `comp-lsp`) |
| Open 1 / 10 / 50 MB | **2.97 / 14.0 / 64.1 ms** | 3.24 / 14.9 / 67.6 ms | Beats bare Vim across all three in-memory sizes |
| Open 100 MB / 1 GB (paged Piece-Table) | **1.33 / 1.30 ms** (**4.15 MB** RSS) | 137 / 1,396 ms (1,192 MB RSS) | **~1,074× faster** & **~287× less RAM** at 1 GB; `F5` unlocks OOM-safe O(log P) editing |
| Typing 1,000 chars (1 / 100 MB) | **2.80 / 2.89 ms** (**4.15 MB** RSS @100 MB) | 2.91 / 3.20 ms (122.4 MB RSS) | **Beats bare Vim on both 1 MB & 100 MB** at **1/29th** the RAM (`0` syscalls/char) |
| Scroll 100 pages (20 MB / 1M lines) | **2.86 ms, 1.84 KB out** | 5.70 ms, 84.57 KB out | **2.0× faster**, **46× less** terminal output, lower RSS |
| Search needle at EOF (10 / 100 MB / 1 GB) | **3.11 / 64.8 / 644 ms** (**8.84 MB** RSS) | 20.9 / 225 / 2,714 ms (1,192 MB RSS) | **3.5–6.7× faster**, **1/135th** the RAM at 1 GB |
| Save 10 / 50 MB (wall / writes) | **16.5 / 61.3 ms** (**1.0×** writes) | 22.9 / 106 ms (2.0× writes) | **1.4–1.7× faster** with **half** the disk writes (`51.2 MB` vs `102.4 MB`) |
| Crash-recovery journal (`DRMJRN03`) | **~289 B** delta / **1.0×** dirty-cap RSS | 36 KB swap (1 MB) | Zero-copy `Arc<[u8]>` chunked journaling up to multi-GiB files (`O_NOFOLLOW`, `0600`) |

> **Honest tradeoffs:** Dream wins **14 of 15** pyperf benchmarks against bare Vim 9.1 (startup `1.89×`, open 1 MB–1 GB up to `~1,074×`, typing 1 MB & 100 MB, scroll `2.0×` at `46×` less output, search `3.5–6.7×`, save 10–50 MB at half the disk writes) and wins RAM at every file size (`3.86 MB` startup, `4.15 MB` on 1 GB vs Vim's `1,192 MB`). Bare Vim only edged Save 1 MB (`4.89` vs `5.77 ms` on a 93.5%-full test disk) and has no 256 MiB dirty-edit RAM ceiling on multi-GiB files (Dream enforces a 256 MiB dirty ceiling on `>64 MiB` Piece-Table files for OOM safety).

## v1 Non-Goals

- **NG1. Executable Node.js `.vsix` extension host in v1** — v1 supports pure-Rust declarative `.vsix` assets from local files / Open VSX (color themes, icon packs, snippets, TextMate grammars, language configs) with zero Node.js; an opt-in out-of-process Node/Bun `vscode.*` sidecar is explicitly deferred to post-v1.
- **NG2. Embedded Chromium browser engine** — Dream renders natively via GPUI without embedding Electron, CEF, or OS webviews.
- **NG3. Unlimited dirty-RAM edits on multi-GB files in v1** — Files up to 64 MiB stream-validate and open directly editable; files `>64 MiB` (100 MiB – multi-GiB) open instantaneously in a QEmacs-style disk-backed Piece-Table tier (`4 MiB` LRU read cache, `512 KiB` line index) where `F5` unlocks OOM-safe editing capped at 256 MiB of dirty RAM with atomic streaming save and rebase.
- **NG4. Built-in Debug Adapter Protocol (DAP) UI in v1** — Component slots are reserved for post-v1.

## Building & Testing

Requires Rust `1.88+` for core crates / TUI, and Rust `1.100+` for the unified GPUI+TUI `dream` binary (Edition 2024).

```bash
# Build & run the unified `dream` binary (Desktop IDE + embedded TUI)
cargo run --release --manifest-path crates/dream-ui/Cargo.toml -- path/to/workspace
# Or launch the embedded terminal editor from the same binary:
cargo run --release --manifest-path crates/dream-ui/Cargo.toml -- -nw path/to/file

# Run the standalone minimal TUI editor (~1.8 MB) on any file or folder
cargo run --release -p dream-tui -- path/to/file

# Run all unit, property, crash-recovery, LSP, and headless TUI tests
cargo test --workspace --all-features

# Check wasm32-unknown-unknown compatibility for core crates
cargo check --target wasm32-unknown-unknown -p dream-platform -p dream-buffer -p dream-kernel

# Run Criterion benchmarks
cargo bench -p dream-buffer --bench buffer_bench
```

## License

Licensed under the [MIT License](LICENSE).
