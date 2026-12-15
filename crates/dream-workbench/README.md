# `dream-workbench`

Pure-Rust, `#![forbid(unsafe_code)]`, zero-`cc`, GUI-agnostic IDE workbench state layer built strictly on top of **`dream-sdk`** (`default-features = false, features = ["core", "workspace", "extensibility", "async", "lsp"]`).

Powers **`dream-ui`** (GPUI) while keeping all workbench logic unit-testable at microsecond speed with zero GPU or windowing dependencies:

- **VS Code Modern theme & geometry tokens (`theme`):** Dark Modern (`#181818` chrome / `#1F1F1F` editor / `#0078D4` accent) and Light Modern (`#F8F8F8` / `#FFFFFF` / `#005FB8`), named 1:1 after VS Code color tokens for future `.vsix` theme drop-in.
- **Responsive layout engine (`layout`):** Breakpoint hysteresis (`Compact < 720 px / > 760 px`, `Wide > 1240 px / < 1200 px`), snap-to-collapse sidebar (`< 170 px`), overlay drawer focus-trap / `Esc` / click-outside state, priority-ranked status bar overflow, and tab overflow menu calculation.
- **Editor presentation state (`editor_state`):** Multi-caret & selection model, atomic multi-caret undo grouping + Emacs-style typing undo boundaries, non-mutating IME `PreeditState` overlay, `16–32 MiB` byte-bounded content-hashed line-shaping LRU cache (with `8 KiB` minified-line cap), and dev frame-time histogram (`shape` / `layout` / `paint` vs `8.33 ms` 120 Hz target).
- **Workbench controller (`Workbench`):** Multi-tab state, Folder Explorer async tree, Find bar (`search_buffer_async` up to 1 GiB+), Command Palette fuzzy filter, non-modal conflict/recovery/large-file banners, async completion drain (quietly suppressing superseded `SaveHandle` `Cancelled`), and declarative `WorkbenchEffect` outputs.

## License

Licensed under the [MIT License](../../LICENSE).
