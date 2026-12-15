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

## 4. Responsiveness & 120 Hz Performance Contract

### A. Input & Frame Responsiveness (`< 8.33 ms` / 120 Hz Budget)
- **Apply keystrokes immediately (never delay to vsync):** Apply the first keystroke immediately on arrival via sync `Kernel::apply_edit`, drain any *already-pending* queued input before repainting (true Emacs `input-pending-p` without adding 0–8 ms artificial first-char latency), and coalesce only wheel scroll + redraws (`RedrawCoalescer → cx.notify()`).
- **Content-hashed line-shaping LRU cache (bounded, e.g. 512 entries):**
  - **Key:** `(line_content_hash, style_runs_hash, font_family_id, font_size_bits, font_features_hash, tab_width, wrap_width_px)` — **never** buffer-global `BufferRev`, so editing 1 line achieves **59/60 cache hits** across the visible viewport instead of invalidating every line on each keystroke.
- **Zero-polling redraws:** `RedrawCoalescer` keeps idle CPU at **0%** and collapses 10,000 LSP diagnostics into **1 frame repaint**.
- **Viewport-only soft wrap & OOM-safe minimap:** Word-wrap reflows only the ~60 visible lines on resize. On `> 64 MiB` (`!line_count_exact`) paged files, the minimap renders strictly from already-scanned checkpoints / viewport (or disables cleanly) so it **never** triggers an accidental full-file scan.
- **Measured frame-time telemetry (dev builds):** Instrument and expose a frame-time histogram measuring `shape`, `layout`, and `paint` separately (`p50` / `p95` / `p99` against the `8.33 ms` / 120 Hz target line) — prove the `< 8 ms` claim with real numbers, never assumptions.

### B. Adaptive Layout Responsiveness (Any Window Width / HiDPI)
- **Width breakpoints with hysteresis (no drag-boundary flicker):**
  - **Compact:** enter at `< 720 px`, exit back to Medium at `> 760 px` (`40 px` deadband). Explorer & bottom panel switch to **overlay drawers** with keyboard focus trap, `Esc` dismiss (restoring editor focus), and click-outside dismiss.
  - **Medium (`720–1200 px`):** Docked drag-resizable Explorer (`220–260 px`, clamped), 1–2 editor splits, toggleable bottom panel (`Problems` / `Output`).
  - **Wide:** enter at `> 1240 px`, exit at `< 1200 px`. Docked Explorer + multi-pane splits + optional outline/minimap.
- **Priority-ranked status bar & tab overflow menu:**
  - Status bar items drop lowest-priority first at any width: `filename/dirty` > `Ln/Col` > `trust/conflict` > `LSP` > `line_count` (`+` when `!line_count_exact`) > `editability` > `encoding/EOL`.
  - Tab bar keeps the active tab visible and routes overflow tabs into a keyboard-accessible dropdown (`▾ N`) + Command Palette rather than hidden horizontal scroll.
- **Proportional splits & live zoom:** Split ratios stored as fractions (`0.15..0.85`) for smooth OS window resize; GPUI logical pixels handle Retina/HiDPI natively; live `Ctrl+=` / `Ctrl+-` / `Ctrl+0` zoom updates font metrics & gutter width in one frame.

---

## 5. Milestone 1 — `v0.5.0` Workbench Scope

1. **Editor surface:** Virtualized viewport (`read_lines`), line-number gutter, caret + selection + multi-cursor, Unicode & CRLF stepping (`prev_char_boundary` / `next_char_boundary`), mouse click/drag selection, smooth wheel scroll, IME preedit, inline diagnostics squiggles & LSP hover/goto-definition.
2. **Workbench chrome (VS Code geography):** Activity bar, collapsible/overlay Folder Explorer (`list_directory_async` + create/rename/delete), multi-tab bar with dirty `[+]` indicators, overflow menu & close guard, split panes, priority-ranked status bar (`LargeFileReadOnly` unlock control), non-modal banners (`DiskConflict`, crash `RECOVERY`, update available), and Command Palette.
3. **Zero-block async UX:** Reserved durable save & `flush_journal_async` lane, graceful `DreamRuntime::shutdown()` on app quit, cancellable `search_buffer_async` find bar (works up to 1 GiB+).

---

## 6. Next After `v0.5.0`

- **`v0.6.0+` — `comp-boa` & `comp-vscode`:** See [comp-js-vscode-plan.md](comp-js-vscode-plan.md).
