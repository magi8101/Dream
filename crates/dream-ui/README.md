# `dream-ui` (`dream` Unified Binary)

Unified cross-platform **Dream** binary (`dream`) combining:
- **Native GPUI Desktop IDE (`GPUI 0.3.0`, Apache-2.0)** over `dream-workbench`, `dream-sdk`, and pure-Rust Markdown / CSV / PDF / JSON / TOML / Hex / Image readers — featuring GUI `DRMJRN03` crash recovery (shared with `dream -nw`), real cross-OS PTY & split terminals (`portable-pty` + `vt100`, `Ctrl+\`` / `Ctrl+Shift+5`), side-by-side Split Editor (`Ctrl+\`), and crisp GPU vector SVG icons.
- **Embedded `dream-tui` Terminal Editor** via `dream-sdk`'s `tui` feature — launch directly with `dream -nw` / `dream --tui` (or automatically when running headless over SSH / TTY without `DISPLAY` or `WAYLAND_DISPLAY` on Linux/Unix).
- **Single External Version (`../../VERSION`):** `build.rs` injects `DREAM_RELEASE_VERSION` so `--version`, `-nw --version`, `--update`, and the About toast all track the repo-root `VERSION` file.

> **Workspace isolation:** `dream-ui` is an isolated crate (`exclude = ["crates/dream-ui"]` in root `Cargo.toml`) so the pure-Rust core crates (`dream-platform` → `dream-sdk` → `dream-workbench`) preserve strict zero-`cc` builds and fast `wasm32` checks while `dream-ui` pulls GPUI's native GPU/windowing stack.

## Building & Running

```bash
# Build the unified `dream` binary (Desktop IDE + embedded TUI)
cargo build --release --manifest-path crates/dream-ui/Cargo.toml

# Launch the native Desktop IDE
./crates/dream-ui/target/release/dream path/to/workspace

# Launch the embedded terminal editor (TUI)
./crates/dream-ui/target/release/dream -nw path/to/file
```

## License

Licensed under the [MIT License](../../LICENSE).
