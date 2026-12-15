# `dream-ui` (GPUI) Workbench Architecture Plan (`v0.5.0`)

> **Goal:** Build Dream's cross-platform native desktop IDE workbench (`dream-ui`) on **GPUI (`0.3.0`, Apache-2.0)** strictly on top of **`dream-sdk`** (`default-features = false, features = ["async", "lsp"]`) — single GUI framework, zero webview/Chromium, zero `egui`, zero Slint licensing encumbrance, and zero regressions to the 6 core crates' `#![forbid(unsafe_code)]` / zero-`cc` guarantees.

---

## 1. Locked GUI Stack Decision

- **Single GUI framework: GPUI (`0.3.0`, standalone Apache-2.0)**
  - Built specifically for a 120 Hz code editor (8.33 ms frame budget, GPU scene rendering, retained entity invalidation via `cx.notify()`).
  - Native text shaping (`CoreText` / `DirectWrite` / `cosmic-text`) with `ShapedLine::index_for_x` / `x_for_index` in exact UTF-8 byte offsets — matching `dream-kernel`'s raw-byte model 1:1.
  - First-class OS IME (`EntityInputHandler`) and headless CI testing (`gpui::TestAppContext`).
- **Ruled out:**
  - **Rune:** Removed (`rune.toml` / `.rune-pin.json` deleted); replaced by standalone GPUI.
  - **Slint:** Ruled out on triple licensing (GPLv3 / mandatory attribution / paid commercial), incompatible with Dream's MIT embedder ecosystem.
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
│  • !Send wake bridge: RedrawCoalescer → bounded(1) → cx.spawn →      │
│    drain_completions() + cx.notify() (zero polling, 1 wake/frame)    │
│  • Executes WorkbenchEffect (clipboard, dialogs, quit confirm)       │
└──────────────────────────────────┬───────────────────────────────────┘
                                   │
┌──────────────────────────────────▼───────────────────────────────────┐
│        dream-workbench (Pure-Rust GUI-Agnostic State Layer)          │
│        #![forbid(unsafe_code)], zero cc, unit-testable at µs         │
│  • Multi-caret & Selection { anchor, focus }, word/line selection    │
│  • Multi-caret undo grouping + Emacs-style typing undo boundaries    │
│  • IME PreeditState overlay (never calls apply_edit until commit!)   │
│  • Tab stack, split-pane layout tree, viewport scroll, dirty guard   │
│  • Async task-drain manager (suppresses superseded SaveHandle Cancel)│
│  • Explorer tree, Command Palette filter, & pure WorkbenchEffect out │
└──────────────────────────────────┬───────────────────────────────────┘
                                   │
┌──────────────────────────────────▼───────────────────────────────────┐
│  dream-sdk 0.4.1+ (default-features = false, features = ["async",    │
│  "lsp"]) — Sync fast-path + Reserved durable save/journal lane +     │
│  >64 MiB paged async save/search + line_count_exact + UTF-8 steps    │
└──────────────────────────────────────────────────────────────────────┘
```

### Why Separate `dream-workbench` from `dream-ui`?
- **Fast headless testing:** Carets, multi-selection, IME preedit overlays, undo grouping, tabs, splits, dirty-close guards, and `WorkbenchEffect` outputs (`CopyToClipboard`, `OpenFileDialog`, `SaveAsDialog`, `ConfirmQuit`, `ShowNotification`) run at pure unit-test speed with zero GPU or windowing dependencies.
- **Core invariant boundary:** The 6 core crates (`dream-platform` → `dream-sdk`) + `dream-workbench` keep strict `#![forbid(unsafe_code)]` and `cargo tree -i cc` = 0. `dream-ui` (which pulls GPUI's OS graphics/windowing crates) is audited separately with `cargo deny check licenses`.
- **Framework insulation:** `dream-ui` stays a thin presentation & OS event adapter; GPUI pre-1.0 API churn never touches workbench or kernel logic.

---

## 3. Milestone 0 — Remaining Pre-Build Gates (Spike Already Half-Done)

The initial GPUI `0.3.0` spike already passed on `muse-box` (`38.2 MiB`, `592` crates, zero-polling wake proven). **Do not rebuild the passing spike** — close only the 4 remaining gates before building the full workbench:
1. **License audit:** Run `cargo deny check licenses` on the 592-crate GPUI transitive tree (flag any GPL/LGPL/MPL/proprietary font licenses).
2. **Text shaping accuracy:** Verify `ShapedLine::index_for_x` / `x_for_index` on ASCII, `é🦀`, CJK, and tabs.
3. **Headless CI testing:** Verify frame/input/save tests run cleanly under `gpui::TestAppContext` with no X11/GPU required.
4. **Accessibility audit:** Verify GPUI `0.3.0`'s AccessKit / screen-reader status (VoiceOver / UIA / AT-SPI) up front and document platform support honestly rather than retrofitting later.

---

## 4. Responsiveness, Editing Semantics & 120 Hz Contract

### A. Input, Wake Bridge & Frame Budget (`< 8.33 ms` / 120 Hz)
- **Apply keystrokes immediately (never delay to vsync):** Apply the first keystroke immediately on arrival via sync `Kernel::apply_edit`, drain any *already-pending* queued input before repainting (true Emacs `input-pending-p` without adding 0–8 ms artificial first-char latency), and coalesce only wheel scroll + redraws.
- **`!Send` GPUI wakeup bridge:** Because GPUI's `App`/`Context<V>` are `!Send`, `RedrawCoalescer` cannot invoke `cx.notify()` directly from worker threads. Wire `RedrawCoalescer::new` to call `try_send(())` on a `bounded(1)` channel, and run one lightweight foreground `cx.spawn` task that awaits `rx.recv().await`, calls `begin_frame()`, drains completions, and invokes `cx.notify()` (~20 lines, 0% idle CPU, 1 wake/frame max).
- **Byte-bounded content-hashed line-shaping LRU cache (`16 MiB` default, `32 MiB` max):**
  - **Key:** `(line_content_hash, style_runs_hash, font_family_id, font_size_bits, font_features_hash, tab_width, wrap_width_px)` — **never** buffer-global `BufferRev`, keeping ~59/60 cache hits per keystroke.
  - **Ultra-long / minified line cap:** Cap per-line shaping and syntax lexing to a visible horizontal window (`4–8 KiB` around `scroll_x`) and never cache lines exceeding that cap, so a 500 KB single-line minified JS bundle stays within the 8.33 ms budget.
- **OOM-safe soft wrap & minimap:** Soft-wrap reflows only the ~60 visible lines on resize. On `> 64 MiB` (`!line_count_exact`) paged files, the minimap renders strictly from viewport / already-scanned checkpoints (or disables cleanly) so it **never** triggers an accidental full-file scan.
- **Measured dev frame-time telemetry:** Instrument dev builds with a frame-time histogram measuring `shape`, `layout`, and `paint` separately (`p50` / `p95` / `p99` vs the `8.33 ms` / 120 Hz line) — prove the `< 8 ms` claim with real numbers.

### B. Editing Semantics (IME, Syntax Highlighting, Multi-Caret Undo)
- **IME preedit overlay (never `apply_edit` until commit):** While composing, `dream-workbench` holds `preedit: Option<PreeditState { anchor_byte, text, cursor_in_preedit }>`. The `Kernel` buffer stays **untouched** (zero undo entries, zero `DRMJRN03` journal deltas, zero dirty flip, zero LSP `didChange` churn); the renderer splices underlined `preedit.text` visually at `anchor_byte`. Only IME **commit** executes `Kernel::apply_edit`; cancel/blur simply clears `preedit`.
- **Syntax highlighting (`v0.5.0` scope — intentionally NOT bundled):**
  - `dream-ui` `v0.5.0` does **not** ship built-in language lexers or bundled grammars. It renders crisp plain text plus `comp-lsp` diagnostics / semantic tokens (`DecorationKind::SemanticToken`) when an LSP server is attached.
  - Syntax highlighting and color themes are installed on demand from VS Code marketplace extensions (`.vsix`) in **`v0.6.0+` (`comp-vscode`)**, keeping `dream-ui` lean and decoupled from language grammar maintenance.
- **Multi-caret undo grouping:**
  - All carets' edits from a single keystroke commit as **1 atomic undo entry** (requires a small additive `apply_multi_edit` / undo-group primitive in `dream-kernel` so multi-caret undo/redo/`rev`/journal stay 1-to-1 atomic).
  - Consecutive plain-character inserts coalesce by Emacs-style undo boundaries (~400 ms idle, whitespace/newline, cursor jump, paste, or insert↔delete switch).

### C. Adaptive Layout Responsiveness (Any Window Width / HiDPI)
- **Width breakpoints with hysteresis (no drag-boundary flicker):**
  - **Compact:** enter at `< 720 px`, exit back to Medium at `> 760 px` (`40 px` deadband). Explorer & bottom panel switch to **overlay drawers** with keyboard focus trap, `Esc` dismiss (restoring editor focus), and click-outside dismiss.
  - **Medium (`720–1200 px`):** Docked drag-resizable Explorer (`220–260 px`, clamped), 1–2 editor splits, toggleable bottom panel (`Problems` / `Output`).
  - **Wide:** enter at `> 1240 px`, exit at `< 1200 px`. Docked Explorer + multi-pane splits + optional outline/minimap.
- **Priority-ranked status bar & tab overflow menu:**
  - Drop status bar items lowest-priority first at any width: `filename/dirty` > `Ln/Col` > `trust/conflict` > `LSP` > `line_count` (`+` when `!line_count_exact`) > `editability` > `encoding/EOL`.
  - Active tab stays visible; hidden tabs move into a keyboard-accessible overflow dropdown (`▾ N`) + Command Palette rather than hidden horizontal scroll.
- **Proportional splits & live zoom:** Split ratios stored as fractions (`0.15..0.85`); GPUI logical pixels handle Retina/HiDPI natively; live `Ctrl+=` / `Ctrl+-` / `Ctrl+0` zoom updates font metrics & gutter width in one frame.

---

## 5. Milestone 1 — `v0.5.0` Workbench Scope

1. **Editor surface:** Virtualized viewport (`read_lines`), line-number gutter, caret + selection + multi-cursor (atomic undo), Unicode & CRLF stepping (`prev_char_boundary` / `next_char_boundary`), mouse click/drag selection, smooth wheel scroll, IME preedit overlay, plain-text rendering + `comp-lsp` semantic tokens, inline diagnostics squiggles & LSP hover/goto-definition.
2. **Workbench chrome (VS Code geography):** Activity bar, collapsible/overlay Folder Explorer (`list_directory_async` + create/rename/delete), multi-tab bar with dirty `[+]` indicators, overflow menu & close guard, split panes, priority-ranked status bar (`LargeFileReadOnly` unlock control), non-modal banners (`DiskConflict`, crash `RECOVERY`, update available), and Command Palette.
3. **Zero-block async UX:** Reserved durable save & `flush_journal_async` lane, graceful `DreamRuntime::shutdown()` on app quit, cancellable `search_buffer_async` find bar (works up to 1 GiB+).

---

## 6. Next After `v0.5.0`

- **`v0.6.0+` — `comp-boa` & `comp-vscode`:** See [comp-js-vscode-plan.md](comp-js-vscode-plan.md).
