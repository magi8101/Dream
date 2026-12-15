# `dream-ui` (GPUI) Workbench Architecture Plan (`v0.5.0`)

> **Goal:** Build Dream's cross-platform native desktop IDE workbench (`dream-ui`) on **GPUI (`0.3.0`, Apache-2.0)** strictly on top of **`dream-sdk`** (`default-features = false, features = ["async", "lsp"]`) — single GUI framework, zero webview/Chromium, zero `egui`, zero Slint licensing encumbrance, and zero regressions to the 6 core crates' `#![forbid(unsafe_code)]` / zero-`cc` guarantees.

---

## 1. Locked GUI Stack Decision

- **Single GUI framework: GPUI (`0.3.0`, standalone Apache-2.0)**
  - Built specifically for a 120 Hz code editor (8 ms frame budget, GPU scene rendering, retained entity invalidation via `cx.notify()`).
  - Native text shaping (`CoreText` / `DirectWrite` / `cosmic-text`) with `ShapedLine::index_for_x` / `x_for_index` in exact UTF-8 byte offsets — matching `dream-kernel`'s raw-byte model 1:1.
  - First-class OS IME (`EntityInputHandler`) and headless CI testing (`gpui::TestAppContext`).
- **Ruled out:**
  - **Rune:** Removed (`rune.toml` / `.rune-pin.json` deleted); replaced by standalone GPUI.
  - **Slint:** Ruled out on triple licensing (GPLv3 / mandatory attribution / paid commercial), incompatible with Dream's permissive MIT/Apache-2.0 embedder ecosystem.
  - **Tauri / Webviews:** Ruled out to preserve Dream's native-canvas latency, low idle RAM, and zero-JS-bridge keystroke path.
  - **Dual-framework maintenance:** `dream-ui` ships **one** GUI framework only (GPUI).

---

## 2. Two-Layer Workbench Split

```text
┌──────────────────────────────────────────────────────────────────────┐
│               dream-ui (Thin GPUI 0.3.0 Renderer & Events)           │
│  • GPU viewport painting, ShapedLine pixel↔byte, EntityInputHandler  │
│  • Activity bar, Explorer tree, Tabs, Split panes, Status bar        │
│  • Command palette, Diagnostics panel, Theme styling                 │
│  • RedrawCoalescer → cx.notify() (zero polling, 1 wake/frame max)    │
└──────────────────────────────────┬───────────────────────────────────┘
                                   │
┌──────────────────────────────────▼───────────────────────────────────┐
│        dream-workbench (Pure-Rust GUI-Agnostic State Layer)          │
│        #![forbid(unsafe_code)], zero cc, unit-testable at µs         │
│  • Multi-caret & Selection { anchor, focus }, word/line selection    │
│  • IME preedit range mapped onto Kernel::apply_edit                  │
│  • Tab stack, split-pane layout tree, viewport scroll, dirty guard   │
│  • Async task-drain manager (suppresses superseded SaveHandle Cancel)│
│  • Explorer tree & Command Palette fuzzy-filter state                │
└──────────────────────────────────┬───────────────────────────────────┘
                                   │
┌──────────────────────────────────▼───────────────────────────────────┐
│  dream-sdk 0.4.1+ (default-features = false, features = ["async",    │
│  "lsp"]) — Sync fast-path + Reserved durable save/journal lane +     │
│  >64 MiB paged async save/search + line_count_exact + UTF-8 steps    │
└──────────────────────────────────────────────────────────────────────┘
```

### Why Separate `dream-workbench` from `dream-ui`?
- **Fast headless testing:** Carets, multi-selection, IME edits, tabs, splits, dirty-close guards, and async task drains run at pure unit-test speed with zero GPU or windowing dependencies.
- **Core invariant boundary:** The 6 core crates (`dream-platform` → `dream-sdk`) + `dream-workbench` keep strict `#![forbid(unsafe_code)]` and `cargo tree -i cc` = 0. `dream-ui` (which pulls GPUI's OS graphics/windowing crates) is audited separately with `cargo deny check licenses`.
- **Framework insulation:** `dream-ui` stays a thin presentation & OS event adapter; GPUI pre-1.0 API churn never touches workbench or kernel logic.

---

## 3. Milestone 0 — Pass/Fail GPUI `0.3.0` Spike (Gate Before Full Workbench)

Before building the full VS Code-style workbench, run a tight ~500-LOC spike against `dream-sdk` (lean features) and verify 4 concrete gates:
1. **Clean crates.io `gpui = "0.3.0"` build** (no git dep) + `cargo deny check licenses` audit on the transitive tree; record cold build time, binary size, and crate count.
2. **Zero-polling wakeup:** `RedrawCoalescer` wakes a GPUI view cleanly via `cx.notify()` on async open & async save completion (zero timer polling).
3. **Native text shaping & large files:** `TextSystem::shape_line` pixel↔byte click/caret accuracy across ASCII, `é🦀`, CJK, and tabs; 70 MiB file opens in ~3 ms showing `1094+ lines` (`!line_count_exact`), `F5` / button unlocks editing, and `save_buffer_async` saves at flat RSS.
4. **Headless CI testing:** Frame/input/save tests pass under `TestAppContext` with no X11/GPU required.

*(Only if GPUI `0.3.0` hits a hard crates.io/platform blocker during Milestone 0 do we reconsider a permissive fallback such as Floem or egui.)*

---

## 4. Milestone 1 — `v0.5.0` Workbench Scope

1. **Editor surface:** Virtualized viewport (`read_lines`), line-number gutter, caret + selection + multi-cursor, Unicode & CRLF stepping (`prev_char_boundary` / `next_char_boundary`), mouse click/drag selection, smooth wheel scroll, IME preedit, inline diagnostics squiggles & LSP hover/goto-definition.
2. **Workbench chrome (VS Code geography):** Activity bar, collapsible Folder Explorer (`list_directory_async` + create/rename/delete), multi-tab bar with dirty `[+]` indicators & close guard, split panes, status bar (`line_count` with `+` when `!line_count_exact`, encoding, EOL, Ln/Col, LSP status, `LargeFileReadOnly` unlock control), non-modal banners (`DiskConflict`, crash `RECOVERY`, update available), and Command Palette.
3. **Zero-block async UX:** Reserved durable save & `flush_journal_async` lane, graceful `DreamRuntime::shutdown()` on app quit, cancellable `search_buffer_async` find bar (works up to 1 GiB+).

---

## 5. Next After `v0.5.0`

- **`v0.6.0+` — `comp-boa` & `comp-vscode`:** See [comp-js-vscode-plan.md](comp-js-vscode-plan.md).
