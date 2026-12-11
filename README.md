# Dream

**Dream** is a cross-platform IDE written in pure Rust (`#![forbid(unsafe_code)]`) that reimagines QEmacs's editing model as a minimal **Editor Microkernel** and generic shell, with optional default components built on [Rune](https://github.com/anomalyco/rune).

## Architecture

- **Pure-Rust Microkernel (`dream-platform`, `dream-buffer`, `dream-kernel`)**
  - Zero GUI/Rune dependencies, zero `unsafe` code, zero `mmap`, zero C/C++ build dependencies.
  - Raw-byte, encoding-aware buffer engine with lossless line-level patching, CRLF/LF/Mixed preservation, O(1) copy-on-write snapshots, unified undo/redo DAG, crash recovery journal, and generational handle APIs.
  - Embeddable as a headless native library (Rust, C-ABI, Python/PyO3, or `wasm32`).
- **Generic Shell (`dream-ui`) & Optional Default Components (`comp-*`)**
  - Thin, feature-agnostic Rune shell (`Dock`, `TabStrip`, `CommandPalette`, `Menubar`, multi-window tear-out) with optional default components (`comp-code`, `comp-workspace`, `comp-lsp`, `comp-terminal`, `comp-qemacs`, `comp-media`, `comp-psychoscript`, `comp-mcp`, `comp-vscode-compat`) selected via Cargo features.
  - Developers can build independent components on top of `dream-kernel` using Dream's Component API with live hot reload.

## Target Platforms

- Linux (Wayland & X11)
- macOS (Apple Silicon & Intel, Native Metal)
- Windows 10/11 (x86_64 & ARM64, Direct3D 12 + WARP)
- `wasm32-unknown-unknown` for `dream-kernel` (`core` feature)

## v1 Non-Goals

- **NG1. Executable Node.js `.vsix` extension host in v1** — v1 supports pure-Rust declarative `.vsix` assets from local files / Open VSX (color themes, icon packs, snippets, TextMate grammars, language configs) with zero Node.js; an opt-in out-of-process Node/Bun `vscode.*` sidecar is explicitly deferred to post-v1.
- **NG2. Embedded Chromium browser engine** — Preview uses Rune's native Markdown + Mermaid + math + structured HTML/XML renderer.
- **NG3. Editable Tier B (multi-GB text) in v1** — Very large files open in a read-only positional-read pager with streaming search.
- **NG4. Built-in Debug Adapter Protocol (DAP) UI in v1** — Component slots are reserved for post-v1.

## Development

```bash
# Run workspace tests
cargo test --workspace

# Check wasm32 compatibility for the microkernel core (once dream-kernel is added)
cargo check --target wasm32-unknown-unknown -p dream-kernel --no-default-features --features core
```
