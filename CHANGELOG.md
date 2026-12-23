# Changelog

All notable changes to **Dream** are documented in this file.

## [0.5.7] - 2026-12-23

### Added — Pure-Rust Mermaid Diagrams, Upgraded GitHub Markdown, Settings UI, Workspace LSP & Problems Panel, Word Wrap & Overview Ruler
- **Pure-Rust Mermaid Diagram Rendering (`dream-ui`):**
  - Added `mermaid-rs-renderer 0.3` (`MIT`, pure Rust, `default-features = false`, zero Node.js / zero browser) rendered natively via GPUI's built-in SVG rasterizer (`Image::from_bytes(ImageFormat::Svg, ...)`).
  - **Standalone `.mmd` / `.mermaid` files (`ReaderKind::Mermaid`):** Open in live Split Preview (`Diagram`) by default with zoom controls (`−`, `100%`, `+`, reset), `Copy SVG`, and live syntax-error reporting.
  - **Inline ```` ```mermaid ```` blocks in Markdown:** Rendered directly inside Markdown Preview with `Copy Source` and `Copy SVG` actions, revision/hash-cached per theme (`Theme::dark()` / `Theme::modern()`).
- **Upgraded GitHub-Flavored Markdown Reader (`comp-markdown`, `dream-workbench`, `dream-ui`):**
  - Revision-keyed `MarkdownDocument` cache in `ReaderViewState` (zero re-parsing while scrolling or hovering).
  - **13-language syntax-highlighted fenced code blocks** via `LanguageId::from_fence_tag()` + `tokenize_line()` with horizontal scrolling and 500-line cap indicator.
  - **GitHub Alerts / Callouts** (`> [!NOTE]`, `> [!TIP]`, `> [!IMPORTANT]`, `> [!WARNING]`, `> [!CAUTION]`) styled with colored accent bars and tinted backgrounds for Dark & Light themes.
  - **Native Shields.io & GitHub Actions badge pills** (`Inline::Badge`), **HTML `<p align="center"><img .../></p>`** (`Block::HtmlImage`) with relative local image rendering, **`<details><summary>`** (`Block::Details`), **`<kbd>`** keycaps, **`***bold italic***`**, true **nested lists** with child blocks, **table column alignment**, and a toggleable **Outline / Table of Contents** bar.
- **Strict-Subset `settings.toml` & Visual Settings Overlay (`dream-workbench`, `dream-ui`):**
  - Added zero-dep `[editor]` / `[ui]` / `[lsp]` TOML subset parser and atomic writer (`DreamDirs::resolve().config_dir/settings.toml`) with graceful warnings on unknown keys or malformed values, plus an interactive **`Ctrl+,`** Settings overlay.
- **Workspace-Scoped LSP Host & VS Code-Style Diagnostics (`dream-workbench`, `dream-ui`):**
  - Added `LspHost` with explicit Workspace Trust gating, automatic `shutdown`/`exit`/`kill` on workspace switch or drop, and exponential crash-restart backoff (`1s → 2s → 4s → 8s → 16s`, max 5 restarts / 60 s).
  - Added VS Code-style **Problems panel** (`Ctrl+Shift+M` / clickable bottom-left `⊗ N  ⚠ M` status bar pill) with `Trust & Start LSP` / `Stop LSP` controls, clickable `[Ln X, Col Y]` jump rows, and post-shape wavy squiggly underlines (`#F14C4C` / `#CCA700` / `#3794FF`) painted with zero `ShapeCacheKey` impact.
- **Word Wrap (`Alt+Z`) & Cached Overview Ruler (`dream-ui`):**
  - Added `Alt+Z` Word Wrap toggle (auto-disabled on `>64 MiB` disk-paged files to preserve `O(1)` scroll math) and a zero-scan Overview Ruler plotting cached caret, LSP diagnostic, and Find match markers.

### Fixed & Hardened
- **Security — PDF Stack Overflow Mitigation (`comp-pdf`, Dependabot #1/#2/#3):**
  - Upgraded `lopdf` `0.42.0` → `0.48.0` (`default-features = false`, zero `cc` preserved) and added a linear-time $O(N)$ pre-parse nesting-depth guard (`MAX_PDF_NESTING_DEPTH = 128`, skipping binary `stream ... endstream` payloads and strings) with regression unit tests.
- **TUI Explorer & Status Bar Overflow Fix (`dream-tui`):**
  - Added `truncate_with_ellipsis()` with a 1-column right margin before the explorer separator `│` and full-width selected-row highlight so long filenames and status banners cleanly truncate with `…` instead of colliding with pane borders.
- **Faster TUI Crash-Recovery Flush & Installer Tag Validation (`dream-tui`, `docs/public/install.{sh,ps1}`):**
  - Tightened TUI journal flush debounce from `2 s` → `250 ms` and enforced strict `^v[0-9]+\.[0-9]+\.[0-9]+$` release tag validation in both shell and PowerShell installers.

## [0.5.6] - 2026-12-22

### Added — Cross-OS Desktop Integration ("Open with Dream"), Git Branch Pill & Multi-Caret Editing Polish
- **Cross-OS Zero-Privilege Desktop Integration (`dream-platform`, `dream-sdk`, `dream-ui`, `dream-tui`, installers):**
  - Added `dream_platform::desktop` (`DesktopAppSpec`, `DesktopInstallReport`, `install_desktop_integration`, `uninstall_desktop_integration`, re-exported in `dream_sdk::platform`) plus unified CLI flags **`dream --install-desktop`** and **`dream --uninstall-desktop`**.
  - **Windows (zero Admin):** Creates `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Dream.lnk` via `WScript.Shell` COM and registers exact user-scoped `HKCU\Software\Classes\{*,Directory,Directory\Background}\shell\Dream` (`"Open with Dream"`) entries; uninstall deletes only those exact 3 keys.
  - **macOS (zero `sudo`):** Creates `~/Applications/Dream.app` (`Info.plist` with `CFBundleDocumentTypes` for files & folders + POSIX launcher + best-effort `lsregister`) and a Finder Quick Action (`~/Library/Services/Open with Dream.workflow`).
  - **Linux (zero `sudo`):** Installs `~/.local/share/icons/hicolor/scalable/apps/dream.svg`, `~/.local/share/applications/dream.desktop` (`MimeType=text/plain;inode/directory;`), a Nautilus right-click script, and a KDE Dolphin ServiceMenu (auto-skips cleanly on headless SSH hosts unless `--force`).
  - **Automatic for `dream --update` users:** `dream --update` runs `<new_binary> --install-desktop` best-effort right after replacing the binary (never failing an update), and `install.sh` / `install.ps1` delegate directly to `dream --install-desktop` / `--uninstall-desktop`.
- **Zero-Dep Git Branch Status Pill (`dream-workbench`, `dream-ui`):**
  - Reads `.git/HEAD` directly in pure Rust (handling standard repos, worktrees & submodules via `gitdir:` files, detached HEAD short SHAs, and nested subdirectories) and displays `⎇ <branch>` in the bottom-left status bar.
- **Multi-Caret Move/Duplicate Lines, Bracket Jump & Sleek Tab/Status Polish (`dream-workbench`, `dream-ui`):**
  - Upgraded `Alt+Up`/`Alt+Down` (`move_active_line`) and `Shift+Alt+Down` + new `Shift+Alt+Up` (`duplicate_active_lines`) to operate across all active carets as contiguous blocks with **single-step atomic undo**.
  - Added **Jump to Matching Bracket (`Ctrl+Shift+\`)** using the shared `±8 KiB` bounded bracket matcher (`O(1)` even on 1 GiB files).
  - Double-clicking empty space on the tab bar opens a new untitled tab; `Ctrl+=`/`Ctrl+-`/`Ctrl+0` zoom now clears the shape cache, updates the status bar with a clickable font-size pill (`14px` to reset), and persists immediately to `session.conf`.

## [0.5.5] - 2026-12-21

### Added — Syntax Highlighting, Welcome Screen, VS Code Editing Ergonomics, Platform Hardening & SDK Upgrades
- **`O(viewport)` Pure-Rust Syntax Highlighting (`dream-workbench`, `dream-ui`):**
  - Zero-dependency, `#![forbid(unsafe_code)]` tokenizer for **13 languages** (Rust, JavaScript, TypeScript, Python, JSON, TOML, Markdown, C, C++, Go, Shell, HTML/Astro/SVG, CSS) with VS Code Dark+ / Light+ token palettes.
  - Uses 64-line checkpointed `SyntaxStateCache` + bounded 64 KiB lookback for `>64 MiB` paged files, accurately tracking nested Rust block comments (`/* /* */ */`), Rust raw strings (`r##"..."##`), Python raw/triple-quoted strings, JS/TS regex-vs-division and nested template `${ ... }`, non-nested C/C++/Go block comments, Markdown fence lengths, and HTML comments, with automatic shape-cache `style_hash` invalidation on edits.
- **Welcome Screen, Persisted Recent Files & Find/Breadcrumb Polish (`dream-workbench`, `dream-ui`):**
  - Two-column Welcome view with OS-aware shortcuts (`Cmd` on macOS, `Ctrl` on Linux/Windows), `Toggle Terminal`, and clickable Recent Files persisted in `session.conf` (`0600` on Unix, capped at 10 entries / 512 bytes per path) with a `Clear` button.
  - Clickable breadcrumbs revealing parent directories in the Explorer, plus a time-budgeted Find match counter (12 ms budget / 10,000 match cap, `"3 of 14 · Ln X, Col Y"`) and **`Aa`** case-sensitive toggle.
- **VS Code Commands, Codicon SVGs, Open Editors Popover & Hover Polish (`dream-workbench`, `dream-ui`):**
  - Added everyday commands & shortcuts: `Ctrl+/` (`ToggleComment`), auto-indent `Enter`, `Tab`/`Shift+Tab` indent/outdent, smart auto-closing pairs (selection wrap, type-over, backspace pair-delete, suppressed inside strings/comments), `Transform to Uppercase/Lowercase`, `Sort Lines Asc/Desc`, `Trim Trailing Whitespace`, `Join Lines`, `Explorer: Collapse Folders`, `File: Save All`, and `File: Revert File`.
  - Upgraded to crisp Codicon SVGs across tabs, file types, dirty dot, and close buttons; added a responsive scrollable **Open Editors** popover (`N ▾`) with per-tab close and `Close All`; added live hover highlights for Explorer rows, editor lines, and gutter line numbers.
- **`dream-platform` Cross-OS Primitives (`dream-platform`):**
  - Added `DreamDirs::resolve()`, `ensure_private_dir()` (`0o700` on Unix), `probe_display() -> DisplayState`, `HostArch`, 500 ms timeout-capped `hydrate_macos_login_path()` (wired into macOS GUI startup), `wasm32` percent-encoded `file://` URIs, and disk-verified Unix `default_shell()`.
- **`dream-sdk` `v0.5.5` Facade & Optional `readers` Feature (`dream-sdk`):**
  - Bumped `SDK_API_VERSION` to `(0, 5, 5)` and unified all workspace crate versions to `0.5.5`.
  - Added optional `features = ["readers"]` exposing `dream_sdk::readers::{markdown, csv, data}` (native + `wasm32`) and `dream_sdk::readers::pdf` (native), re-exported `MAX_RECOVERY_JOURNAL_BYTES` in `dream_sdk::buffer::recovery`, and added `HostArch`, `HostOs`, `DisplayState`, `DreamDirs`, `probe_display`, and `ensure_private_dir` to `dream_sdk::prelude`.

### Fixed — Editor Caret Accuracy, Security, Display Probing, Paged Buffer API & WASM Memory
- **Editor Click-to-Caret & Edit Offset Drift (`dream-ui`):** Resolved exact `line_start` / `line_end_raw` per visible row via `kernel.pos_to_byte(bid, TextPosition { line, col: 0 }, Utf8Bytes)` instead of summing newline-stripped line lengths, fixing edits landing on the wrong offset on lines below row 0.
- **Tab-Close Focus Steal (`dream-workbench`):** Closing a tab to the left of the active tab now decrements `active_tab` instead of jumping focus.
- **Scoped `TrustToken` PATH-Hijack & Env-Injection Hardening (`dream-platform`):** `mint_scoped` now resolves the canonical executable path fresh per mint (supporting `rustup` shim updates) and blocks `PATH`, `LD_PRELOAD`, `LD_LIBRARY_PATH`, `LD_AUDIT`, and `DYLD_*` overrides on scoped commands only (unscoped interactive terminals retain full environment freedom).
- **Headless `--gui` Hang & Stale Wayland/X11 Socket Fallback (`dream-platform`, `dream-ui`):** `probe_display()` verifies the compositor socket actually exists on Linux so stale `WAYLAND_DISPLAY` auto-falls back to `-nw`, and `--gui` on headless systems exits `1` with a clear diagnostic instead of hanging.
- **Windows Atomic Save Sharing-Violation Retries (`dream-platform`):** `fs::rename` retries up to 3× (15/30/45 ms) strictly on Windows raw OS error codes `32` (`ERROR_SHARING_VIOLATION`) and `33` (`ERROR_LOCK_VIOLATION`) without masking ACL `PermissionDenied` errors.
- **Paged-Buffer (`>64 MiB`) Silent-Empty APIs (`dream-buffer`, `dream-sdk`):** `EditBuffer::decoded_utf8()` now returns `None` for disk-backed buffers even after `allow_large_file_editing()`, and new `try_snapshot()`, `try_chunks()`, and `try_raw_bytes()` return `Err(BufferError::PagedBufferUnsupported)` instead of silently returning empty data.
- **WASM Demo Snapshot Memory Leak (`docs/wasm-dream`):** `DreamWasm::generate_large_buffer` now releases retained snapshots from the replaced buffer and caps snapshot retention at 32.

## [0.5.4] - 2026-12-20

### Fixed — macOS Text Rendering & Native Navigation Hotfix
- **macOS Invisible Text / Missing Glyphs (`dream-ui`):** Enabled `gpui_platform`'s `font-kit` feature in `crates/dream-ui/Cargo.toml` so macOS (Apple Silicon & Intel) compiles GPUI's CoreText + `zed-font-kit` `AppleTextSystem` instead of falling back to `NoopTextSystem`. All macOS users should update immediately via `dream --update`.
- **macOS Native Navigation Shortcuts (`dream-ui`):** Added `Option+Left`/`Right` (+`Shift`) word jump/select, `Cmd+Left`/`Right` (+`Shift`) line start/end, `Cmd+Up`/`Down` document start/end, `Cmd+Option+Left`/`Right` tab switching, and `Cmd+Option+T` theme toggle alongside all existing `Cmd+*` and `Ctrl+*` shortcuts.

## [0.5.3] - 2026-12-18

### Added — Explorer File Management, Session Restore, Monospace Typography & Reader Polish
- **Explorer File Management (`dream-workbench`, `dream-ui`):** Create files (`New File`), create folders (`New Folder`), `Rename`, and `Delete` directly from crisp vector buttons in the Explorer header or right-click context menu via an inline Explorer prompt bar — workspace-confined against path traversal and refusing to delete the workspace root.
- **Automatic Session Persistence (`session.conf`):** Atomic write-and-rename session state (`~/.local/state/dream/session.conf` / `%LOCALAPPDATA%\dream\session.conf`) restores your Dark/Light theme, sidebar & terminal panel sizes/visibility, editor font size, and previously open files when launching Dream without explicit file arguments.
- **Platform Monospace Editor Font & Find Bar `Ctrl+A` Hygiene:** Switched the editor canvas to crisp native monospace fonts (`DejaVu Sans Mono` on Linux, `Menlo` on macOS, `Consolas` on Windows), and wired `Ctrl+A` inside Find/Replace and Explorer inline prompts to select/replace the input query cleanly without touching the editor buffer.
- **Inline `StyledText` Markdown & Keyboard Reader Paging:** Upgraded Markdown preview inline rendering to native `gpui::StyledText` highlights (true word-wrapped **bold**, *italic*, ~~strikethrough~~, inline `code`, and underlined links) and added `PageUp`/`PageDown` keyboard paging in the CSV, Hex, JSON, and TOML readers.

### Fixed — Recommended Stability, Security & Data-Loss Prevention Update
- **Broad Linux `glibc <= 2.35` Compatibility (Recommended for all Linux users):** Linux release binaries are now built inside an Ubuntu 22.04 container (`glibc 2.35`) with an automated CI `objdump` symbol-version gate, resolving `GLIBC_2.43 not found` on Pop!_OS 22.04/24.04, Ubuntu 22.04/24.04, Debian 12+, Linux Mint, Fedora, and Arch.
- **Broad macOS Compatibility (`macOS 11+`):** Release builds now target `MACOSX_DEPLOYMENT_TARGET=11.0` so Apple Silicon and Intel binaries run cleanly across macOS 11 through 15+.
- **Windows ConPTY Terminal Reliability:** The integrated PTY reader thread now answers VT100 DSR/CPR (`\x1b[6n`, `\x1b[5n`) and DA1 (`\x1b[c`, `\x1b[0c`) queries immediately across chunk boundaries, preventing Windows ConPTY (`conhost.exe`) startup stalls.
- **Async Save Symlink-Retarget & Parent-Directory TOCTOU Hardening (`dream-kernel`, `dream-sdk`):** `AsyncSavePlan` now carries the opened parent-directory and symlink-target invariants onto the durable worker thread and re-verifies them both before writing and immediately before atomic `rename(2)`, closing the post-dispatch file→symlink swap race.
- **Save-As Symlink Refusal (`dream-kernel`):** `Kernel::save_buffer_as` now refuses saving onto an existing symlink target uniformly across GUI, SDK, and TUI.
- **Paged (`>64 MiB`) Atomic Workspace Rollback (`dream-buffer`):** Implemented `PagedFile::rollback_last_transaction` and wired it into `EditBuffer::rollback_last_transaction_with_edit` so a failed multi-buffer `apply_workspace_edit` cleanly rolls back disk-backed `>64 MiB` buffers without leaving partial mutations or arming redo.
- **Large (`>64 MiB`) Journal Recovery & Partial-Recovery Warnings (`dream-buffer`, `dream-workbench`, `dream-ui`, `dream-tui`):** Upgraded `scan_pending_recoveries` to stream `.dream-journal` records incrementally (supporting journals up to `512 MiB` at bounded RAM instead of skipping `>64 MiB` journals), and added `PendingRecovery::partial_recovery` + `discarded_tail_bytes` so truncated or checksum-corrupted journals surface explicit **⚠ Partial recovery** warnings in both the Desktop IDE and TUI.
- **Async Task Redraw Ordering (`dream-sdk`):** `TaskShared::complete` now triggers `RedrawCoalescer::notify()` before publishing the completed result and waking waiters, eliminating a completion/notification ordering race.

## [0.5.2] - 2026-12-17

### Added — GUI Crash Recovery, Real PTY Split Terminal, Side-by-Side Split Editor, Vector Icons, Installers & Live WASM Docs Site
- **GUI Crash-Recovery Journal (`dream-workbench`, `dream-ui`, `DRMJRN03`):**
  - Wired `dream-sdk`'s reserved durable lane (`DreamRuntime::flush_journal_async`) into `Workbench` so every unsaved edit in the Desktop IDE flushes `DRMJRN03` byte deltas off-thread to the shared OS recovery directory (shared with `dream -nw` so crashes are cross-recoverable between GUI and TUI!).
  - Reopening a file after an abrupt crash/`SIGKILL` detects the matching canonical-path recovery journal and displays a non-modal **`Recover Unsaved Edits` / `Discard`** banner at the top of the editor; clean saves and explicit tab closes automatically clean up stale recovery files.
- **Real Cross-OS PTY Integrated Terminal (`crates/dream-ui`, `portable-pty 0.9` + `vt100 0.18.1`, MIT, `#![forbid(unsafe_code)]`):**
  - Replaced the one-shot piped command runner with a real persistent OS pseudo-terminal (`openpty` on Linux/macOS, ConPTY on Windows) painted directly on GPUI's GPU canvas via a custom `TerminalCanvasElement`.
  - Full interactive shell persistence (`export`, `alias`, virtualenvs, `cd`, job control) and full-screen TUI app support (`vim`, `htop`, `less`, `python3`, `dream -nw`), dynamic `SIGWINCH`/ConPTY grid resize, truecolor/256-color/bold/italic/underline/inverse rendering, 4,000-line scrollback with `↓ +N` jump-to-live button, zero-polling `RedrawCoalescer` wakeups, and leak-free PTY key routing (`Ctrl+C`, `Ctrl+Z`, `Ctrl+D`, `Ctrl+L`, bracketed paste, application-cursor arrows).
  - **Split Terminals & VS Code Terminal Chrome:** Up to 4 side-by-side live PTY panes per group (`Ctrl+Shift+5`), multiple terminal groups (`Ctrl+Shift+\``), automatic VS Code-style right-hand terminal list with split tree & per-pane kill buttons, Maximize/Restore panel toggle, clickable Terminal buttons in the Titlebar, Activity Bar (with live green dot), and Status Bar, plus a dedicated **`Terminal`** top-level menubar item.
- **Side-by-Side Split Editor (`Ctrl+\` / `View > Split Editor Right` / tab-bar split button):**
  - Split any two open files (or two regions of the same file) side-by-side with a draggable center divider, independent scrolling, secondary-pane tab switcher pills, and click-to-focus live editing on both panes.
- **VS Code Codicon-Style GPU Vector SVG Icons (`crates/dream-ui/src/icons.rs`):**
  - Replaced fallback Unicode glyphs across the Activity Bar (dead-center 24×24 vector SVGs + exact 2 px absolute left active indicator bar), Titlebar layout/theme toggles, Explorer tree chevrons/folders/files, Terminal toolbar, and Status Bar with crisp HiDPI GPUI `svg()` icons.
- **Cross-OS One-Line Installers (`docs/public/install.sh` & `docs/public/install.ps1`):**
  - Zero-`sudo` / zero-Admin installers that resolve `releases/latest`, verify SHA-256 against `SHA256SUMS.txt`, install `dream` to `~/.local/bin/dream` (Linux/macOS) or `%LOCALAPPDATA%\Programs\Dream\dream.exe` (Windows), automatically and idempotently add Dream to `bash`/`zsh`/`fish`/`profile` or Windows User `PATH`, register a Linux `.desktop` launcher, and support `--uninstall`. Both scripts are now attached to every GitHub Release.
- **Single External `VERSION` File (`VERSION`, `crates/dream-ui/build.rs`, `dream-tui`):**
  - Moved release version tracking to one repo-root `VERSION` file driving `dream --version`, `dream -nw --version`, `dream --update`, background update checks, About toast, Astro docs install links, and Release CI tag validation — eliminating lockstep internal crate version bumps.
- **Documentation Site & Live WebAssembly Kernel Workbench (`docs/`, `docs/wasm-dream/`, `.github/workflows/docs.yml`):**
  - Built an Astro Starlight + Motion documentation site with 13 guides (including 5 SDK / Build-Your-Own-IDE guides), zero-warning `cargo doc` API reference, honest pyperf benchmark breakdown, and a live browser WebAssembly workbench running the real `dream-kernel` + pure-Rust Markdown/CSV/JSON/TOML readers (`570 KB` `.wasm`), auto-deploying to GitHub Pages.

### Fixed
- **Terminal deep-scrollback crash (`dream-ui`):** Upgraded `vt100` from `0.15.2` to `0.18.1` to fix an upstream subtraction underflow in `visible_rows()` when scrolling further into scrollback than the viewport height, and added a headless regression test covering deep scrollback + split terminals + split editor.

## [0.5.1] - 2026-12-17

### Added — Unified `dream` Binary (Desktop IDE + Embedded TUI) & UI/UX Refinements
- **Single Unified `dream` Binary (`crates/dream-ui`, `dream-sdk` `tui` feature):**
  - `crates/dream-ui` now builds the unified **`dream`** executable embedding **both** the native GPUI Desktop IDE and the full `dream-tui` terminal editor with zero duplicated event-loop code.
  - **Seamless mode switching:**
    - `dream [DIR] [FILES...]` launches the native GPUI Desktop IDE.
    - `dream -nw` / `dream --tui` / `dream --no-window-system` (or any TUI-specific flag: `--hex`, `--no-explorer`, `--lsp`, `--lsp-arg`, `--update`, `--no-update-check`) launches the embedded terminal editor directly.
    - **Headless / SSH auto-fallback:** On Linux/Unix without `WAYLAND_DISPLAY` or `DISPLAY`, running `dream` automatically falls back to the embedded terminal editor instead of failing on a missing compositor (override with `--gui`).
    - Self-updater (`dream --update`) updates the unified `dream` binary directly from GitHub Releases with SHA-256 verification.
  - Extracted `dream_tui::cli::{CliRunConfig, run_cli, run_cli_with_config}` and re-exported it under `dream_sdk::tui` for embedders.
- **Desktop IDE Integrated Terminal & UI/UX Refinements (`dream-workbench`, `dream-ui`):**
  - **Integrated Pure-Rust Terminal (`Ctrl+\`` / `View > Terminal` / `TERMINAL` panel tab):** Multi-session shell tabs (`+` new session, `^C` stop, `Clear`, `Kill`) with live background `stdout`/`stderr` streaming waking GPUI via `RedrawCoalescer` (zero polling), live interactive `stdin` forwarding, ANSI SGR color rendering (16/256/truecolor, bold, dim, `\r` progress overwrites), persistent `cd`/`pwd`/`clear`/`exit`, `Up`/`Down` command history, `Tab` path completion, and bounded 4,000-line OOM-safe scrollback.
  - **Live Find & Bracket Highlights:** In-canvas `O(viewport)` amber highlights for all visible Find matches (with brighter active match highlight), bounded `±8 KiB` matching `()` / `[]` / `{}` bracket highlights around the caret, `2 px` left-gutter active-line accent bar, and scrollbar thumb hover feedback.
  - **Workspace Search in Files (`Ctrl+Shift+F` / `Edit > Find in Files`):** Fast bounded pure-Rust workspace search (skips `.git`, `target`, `node_modules`, binaries, and `>2 MiB` files; capped at 250 hits) in the Search sidebar with scrollable clickable `file:line` results that open the target file and jump straight to the matching line.
  - **Tab & Explorer Context Menus + Middle-Click Close:** Middle-clicking any editor tab closes it cleanly; right-clicking editor tabs opens a floating context menu (`Close`, `Close Others`, `Close All`, `Copy Path`, `Reveal in Explorer`), and right-clicking Explorer rows opens a context menu (`Open`, `Open to Side`, `Copy Path`, `Reveal in OS`, `Refresh`).
  - **Reader Ergonomics:** Markdown preview gains a `28 px` document bar (`words`, `~min read`, `↑ Top`) and a `Copy` button on every fenced code block; CSV viewer adds `↑ Top` / `+100` quick-jump controls; PDF reader supports keyboard page flipping (`Left`/`Right`/`PageUp`/`PageDown`).
- **Single-binary release distribution:** GitHub Releases now build and ship **one unified, Sigstore-attested `dream` binary** per platform (Linux Wayland+X11, macOS arm64/x64, Windows x64) containing both the Desktop IDE and the embedded TUI — no separate `dream-tui` vs `dream-ui` builds. Crates.io publishing remains manual-only (`workflow_dispatch`).

### Fixed
- **Desktop CLI flag handling (`dream-ui`):** Fixed `v0.5.0` CLI argument parsing that silently swallowed `-h`/`--help`, `-V`/`--version`, and unknown flags into opening a GUI window; `dream --help` and `dream --version` now print and exit `0` immediately before GPUI starts, unknown flags exit `2` cleanly, `--` ends option parsing for dash-prefixed filenames, and macOS Finder `-psn_*` launch flags are ignored.

## [0.5.0] - 2026-12-16

### Added — Native Cross-Platform GPUI Desktop IDE (`dream-ui`) & Pure-Rust Readers
- **Native GPU desktop IDE (`dream-ui`, GPUI `0.3.0`, MIT, Linux Wayland+X11 / macOS / Windows):**
  - Built strictly on `dream-workbench` and `dream-sdk` with zero polling (`RedrawCoalescer -> bounded(1) -> cx.notify()`), non-mutating IME preedit overlays, multi-caret editing with atomic undo grouping, and a 16 MiB content-hashed shaping LRU cache (`8 KiB` horizontal cap for minified lines) + 120 Hz `FrameTimeHistogram` (`F12`).
  - **VS Code Modern UX:** Custom Menubar (`File`, `Edit`, `Selection`, `View`, `Go`, `Help`, live `Open Recent ▸`, hover-switching, keyboard navigation, `< 920 px` `☰` compact collapse), centered Command Center (`Ctrl+P` fuzzy Quick Open, `>` Command Palette, `:` Go to Line), native OS Open File / Open Folder / Save As dialogs + drag-and-drop, floating Find & Replace (`Ctrl+F` / `Ctrl+H`), `Ctrl+D` multi-caret, line/word operations, draggable Sidebar/Panel/Split sashes, priority status bar overflow, tab overflow, and Compact `< 720 px` focus-trapped overlay drawers with 40 px breakpoint hysteresis.
  - **Large-file (`> 64 MiB` / 1 GiB+) scrollbar & editing:** Byte-proportional scrollbar on lazily-paged buffers (zero bounce as checkpoints grow), exact grab-offset scrubbing, opaque 14 px track, `F5` unlock banner, and atomic off-thread save.
  - *Scope note:* `v0.5.0` ships plain-text + LSP semantic tokens; downloadable TextMate syntax highlighting and `.vsix` marketplace extensions are planned for `v0.6.0+`.
- **GUI-agnostic workbench crate (`dream-workbench`, `#![forbid(unsafe_code)]`, workspace-only):**
  - Reusable IDE state layer (VS Code Dark/Light Modern themes, layout breakpoint machine, Explorer tree, Quick Open, multi-caret, IME preedit, `Save All`, `Revert File`, recent files/folders).
- **Four pure-Rust, zero-`cc`, `#![forbid(unsafe_code)]` reader components (workspace-only, built into `dream-ui`):**
  - `comp-markdown` (`pulldown-cmark 0.13`): CommonMark + GFM tables/task lists/code blocks with pixel-smooth scrolling and live `Ctrl+Alt+V` Split Preview.
  - `comp-csv` (BurntSushi `csv 1.4`): Streaming RFC 4180 CSV/TSV table viewer (`O(viewport)` RAM on multi-GB CSVs) with delimiter auto-detection and numeric alignment.
  - `comp-pdf` (`lopdf 0.42`): Paginated PDF metadata & text extraction reader with smooth per-page scrolling.
  - `comp-data` (`serde_json 1` + `toml 0.8`): Flattened JSON/TOML tree inspector and streaming `O(viewport)` 16-byte Hex viewer, plus native GPUI image preview (`.png`, `.jpg`, `.webp`, `.gif`, `.bmp`).
- **Release binaries & cross-OS CI:**
  - GitHub Releases now ship Sigstore-attested `dream-ui` (Linux Wayland+X11, macOS arm64/x64, Windows x64) alongside `dream-tui` binaries.
  - `v0.5.0` is distributed directly via GitHub Releases binaries (crates.io publishing is skipped for `v0.5.0` and gated behind manual `workflow_dispatch`; `dream-ui`, `dream-workbench`, and `comp-{markdown,csv,pdf,data}` are marked `publish = false`).

### Fixed
- **Windows paged async save handle stat sync (`dream-buffer`):** Atomically refresh `PagedFile::opened_stat` when reopening the renamed file on Windows so a subsequent save after a concurrent mid-save edit never triggers a false `DiskConflict`.
- **Back-to-back async save race (`dream-sdk`):** Track `last_saved_fp` per buffer inside `DreamRuntime` so rapid `Ctrl+S` saves before UI commit never falsely conflict against the runtime's own preceding write while preserving external `DiskConflict` detection.
- **Security (`comp-pdf`):** Upgraded `lopdf` from `0.35` to `0.42` to resolve the deeply nested PDF object stack-overflow advisory (0 open Dependabot alerts, 0 `cc` dependencies).

## [0.4.1] - 2026-12-15

### Fixed — `dream-sdk` Async GUI Bridge Gaps (Pre-GUI Gate)
- **Reserved durable lane for saves & crash-recovery journal flushes (`dream-sdk`):**
  - Split `DreamRuntime` into a high-priority **durable lane** (`durable_queue`) and a bounded `general_queue` (`DEFAULT_MAX_QUEUED_JOBS = 64`).
  - `save_buffer_async`, `save_snapshot_async`, and the new `flush_journal_async` NEVER return `SdkError::QueueFull` under search/explorer bursts, always preempt queued non-durable work, and are strictly serialized per `BufferId` (`active_durable_buffers`) so concurrent saves never race or rename out of order.
  - Repeated queued saves for the same buffer coalesce via `CoalesceKey::Save(BufferId)` (latest state wins), while incremental journal flushes execute strictly in FIFO order without dropping delta batches.
  - General reads/searches/scans continue to return retryable `SdkError::QueueFull` under saturation.
- **Graceful shutdown draining queued durable saves (`dream-sdk`):**
  - Added explicit `DreamRuntime::shutdown(&mut self)` (also invoked automatically on `Drop`): cancels queued and in-flight non-durable work (searches, directory scans, file loads) immediately so shutdown stays fast, then **drains every queued and in-flight durable save and journal flush to completion** before joining worker threads.
  - Detach-to-completion now holds even across app exit / `DreamRuntime::drop`, and held `SaveHandle`s resolve `Ok(SaveOutcome)` (never `Cancelled`).
- **Off-thread async save & search for `>64 MiB` disk-paged buffers (`dream-buffer`, `dream-kernel`, `dream-sdk`):**
  - `DreamRuntime::save_buffer_async` now supports **both `<= 64 MiB` in-memory and `> 64 MiB` disk-paged (`F5`-enabled) buffers**, streaming `[Piece::Disk + Piece::Mem]` in 64 KiB chunks at flat ~4 MB RSS through an `O_EXCL` `0600` sibling temp file + atomic `rename(2)`.
  - Enforces full kernel safety guards (parent-directory TOCTOU, symlink-retarget, symlink `truename` preservation, external-change `DiskConflict` refusal), supports `SaveHandle::abort_before_rename()` with zero torn files or temp leftovers, and preserves dirty state + valid backing handles when user edits arrive mid-save (rebasing & releasing old inodes cleanly on `SaveOutcome::commit`).
  - Added unified `DreamRuntime::search_buffer_async` supporting cancellable 64 KiB-chunked off-thread search across both `<= 64 MiB` and `> 64 MiB` (1 GiB+) buffers using a zero-copy `PieceTree` clone (~128 KiB scratch RAM).

### Polish & ABI Versioning
- **Honest paged line counts (`BufferInfo.line_count_exact`):** Added `line_count_exact: bool` to `BufferInfo` (always `true` for in-memory `<= 64 MiB` buffers; for `>64 MiB` disk-paged buffers, `false` while `line_count` is a scanned lower bound, flipping `true` only once a full scan reaches EOF and back to `false` on edits that invalidate checkpoints until rescanned).
- **Hardened O(1) UTF-8 char-boundary stepping (`prev_char_boundary` / `next_char_boundary`):** Added `EditBuffer::prev_char_boundary` / `next_char_boundary` and hardened `Kernel::prev_char_boundary` / `next_char_boundary` so both are strict **step functions** (always moving backward/forward, NOT snap-to-self; treating `\r\n` as one unit in `Kernel`), snapping mid-codepoint offsets cleanly to enclosing valid UTF-8 boundaries, stepping 1 byte safely on invalid UTF-8 / orphan continuation bytes across rope and `Piece::Disk`/`Piece::Mem` seams, and verified via proptest against a naive walk.
- **Explicit `RedrawCoalescer` wakeup contract (`SaveHandle` / `AsyncTask`):** Documented and tested that synchronous submission errors do not fire `notify()`, while every accepted handle fires `notify()` on all terminal outcomes (`Ok`, `Cancelled`, `Kernel`, `Io`).
- **ABI & SDK version constants:** Bumped `KERNEL_API_VERSION` to `(0, 2, 0)` for SDK-era async hooks and added `dream_sdk::SDK_API_VERSION` (`(0, 4, 1)`).
- **Zero manifest warnings:** Removed redundant `package.homepage` (identical to `package.repository`) across all 6 crates, clearing all 6× `cargo::redundant_homepage` clippy/publish warnings.
- **TUI UX text fixes (`dream-tui`):** Updated stale `--lsp` `--help` text to reflect scoped per-command trust (does not trust workspace globally) and fixed delta recovery banner wording to show `(N delta(s))` instead of `Unsaved snapshot ... (0 bytes)`.

## [0.4.0] - 2026-12-15

### Added — `dream-sdk` & crates.io Publishing
- **New unified pure-Rust SDK crate (`crates/dream-sdk`, `#![forbid(unsafe_code)]`, zero `cc`):**
  - Curated stable re-exports in `dream_sdk::{prelude, kernel, buffer, platform, async_api, lsp, tui}` — keeping internal storage (`PieceTree`, `PagedFile`, `SlotArena`), `TrustAuthority`, and CLI/`--update` internals private.
  - Ships with `tui`, `lsp`, and `async` enabled by default on native targets; slim GUI and `wasm32` consumers can use `default-features = false` (`core`, `workspace`, `extensibility`, `async`).
  - Full Rustdoc usage guides and runnable `# Examples` doc-tests verified by `cargo test --doc -p dream-sdk`.
- **Runtime-agnostic async GUI bridge (`dream_sdk::async_api`):**
  - Built purely on `std::future::Future`, `std::task::Waker`, and a bounded coalescing `std::thread` worker pool (`2..=4` workers, `DEFAULT_MAX_QUEUED_JOBS = 64`) — zero `tokio` lock-in, works with Rune, `smol`, `pollster`, `tokio`, or built-in `block_on`.
  - Async file open/reload (`LoadedFile::attach` zero double-read), atomic snapshot save (`SaveHandle` detach-to-completion on drop + opt-in `abort_before_rename()` + `SaveOutcome::commit` preserving concurrent edits), cancellable auto-superseding search (`search_gen` prevents stale/partial results), coalesced directory listing & disk-change checks, crash-recovery scanning, and non-blocking explorer filesystem operations.
  - Added `RedrawCoalescer` (`begin_frame()` before `kernel.pump_inbox()`) so 10,000-event LSP floods wake the GUI at most once per frame with zero lost wakeups.
- **Additive kernel hooks for zero-copy async open/save (`dream-buffer` + `dream-kernel`):** Added `EditBuffer::mark_saved_with_fingerprint`, `Kernel::attach_loaded_buffer`, and `Kernel::commit_async_save`.
- **crates.io release automation (`.github/workflows/release.yml`):** Added complete crates.io metadata and per-crate READMEs to all 6 workspace crates, plus an automated release publish job publishing in strict dependency order (`dream-platform → dream-buffer → dream-kernel → comp-lsp → dream-tui → dream-sdk`).

## [0.3.6] - 2026-12-14

### Performance, Security & GUI Gate
- **O(log P) height-balanced `PieceTree` + 4 KiB `Piece::Mem` coalescing + O(1) counters (`dream-buffer`):**
  - Replaced the flat `Vec<Piece>` in `PagedFile` with a height-balanced B-tree (`PieceTree`, `LEAF_MAX_PIECES = 64`, hysteresis `LEAF_MIN_PIECES = 16`, `INTERNAL_MAX_CHILDREN = 32`, `Debug + Clone`).
  - Coalesces adjacent contiguous `Piece::Disk` spans and merges adjacent small `Piece::Mem` spans up to `4 KiB` (20,000 sequential 1-byte appends collapse into 6 pieces total while multi-KiB/multi-MiB `Arc<[u8]>` buffers are never copied, preserving `1.0×` dirty-cap RSS).
  - Both sequential and scattered random-offset edits on `>64 MiB` / multi-GiB files stay flat O(log P); `total_len`, `undo_mem_bytes`, `redo_mem_bytes`, and `dirty_mem_bytes` are maintained incrementally in O(1) without rescanning `undo_stack` or pieces.
  - `read_logical_into` seeks directly in O(log P). Private to `dream-buffer`; `dream-kernel` ABI stays `0.1.0`.
- **Spawn-time trust revocation (`TrustedCommand` in `dream-platform`, breaking 0.3.x API change):**
  - `trusted_background_command(token, program)` now returns a sealed `Result<TrustedCommand, TrustError>` instead of a raw `std::process::Command` (no `&mut Command` / `into_inner()` escape hatch).
  - `TrustedCommand::spawn()`, `.output()`, and `.status()` re-check `TrustStatus::is_active()` right at spawn time, returning `Err(TrustedSpawnError::Trust(TrustError::TokenRevoked))` if workspace trust was revoked after construction. Updated `comp-lsp` accordingly.
- **Named symlink target in live `DiskConflict` banner (`dream-tui`):** When an open dirty plain file is externally replaced by a symlink, the `DiskConflict` banner now displays `CONFLICT: File replaced by symlink -> '<resolved>' — [R]eload from disk / [K]eep edits`.
- **Updated `README.md`** with verified `v0.3.5` pyperf benchmarks (Dream beats bare Vim 9.1 on 14 of 15 benchmarks, including Typing on 1 MB and 100 MB).

## [0.3.5] - 2026-12-14

### UX, Security & Documentation
- **Non-modal Emacs-style update notification (`dream-tui`):** `notify_update_available` now displays a passive banner (`UPDATE AVAILABLE (<tag>) — press F8 for update options (typing unaffected)`) without entering modal prompt mode, so background update checks can never hijack keystrokes or break input coalescing. Press **`F8`** explicitly to open `[U]pdate now | [I]gnore <tag> | [D]isable checks | [Esc] later`.
- **Path-normalized `save_buffer_as` same-path guard (`dream-kernel`):** Normalized candidate paths via `(canonical_parent, file_name)` (collapsing `..` and relative paths without dereferencing the final symlink) plus symlink-alias matching (`alias -> link`), closing all path-spelling bypasses of `save_buffer`'s retarget & conflict guards.
- **Named symlink target in TUI save refusal (`dream-tui`):** When a plain file is replaced by a symlink mid-session, `Ctrl+S` now reports `Save refused: target path is a symlink -> '<resolved>'`, and the unreachable `DiskConflict` retarget banner branch was removed.
- **Updated `README.md`** with verified `v0.3.4` pyperf benchmarks vs bare Vim 9.1.

## [0.3.4] - 2026-12-14

### Security & Performance
- **Closed kernel-API same-path `save_buffer_as` bypass (`dream-kernel` + `dream-tui`):** `Kernel::save_buffer_as(id, path)` now routes through `save_buffer(id)` whenever `path` matches the buffer's assigned path (Emacs `write-file` rule), so embedders can never bypass parent-directory swap, symlink-retarget, or disk-conflict guards. The TUI conflict banner also names the new symlink target when a symlink was retargeted externally.
- **Faster burst typing & clean-quit exit path (`dream-tui`):** Raised `MAX_BATCH_EVENTS` from `128` to `512` (still bounded by the `8 ms` / 120 Hz frame budget, matching Emacs `input-pending-p` redisplay deferral), and skipped writing a fresh recovery journal on explicit user-confirmed `Ctrl+Q` quit (Emacs `kill-emacs` rule; signal/hangup exits and the 2-second idle debounce still flush recovery journals).

## [0.3.3] - 2026-12-14

### Performance & Correctness
- **Eliminated per-keystroke `lstat`/`realpath` syscalls & `BufferInfo` clones (`dream-kernel` + `dream-tui`):**
  - Cached `symlink_target` on `BufferEntry` at open/save/reload/rename time (Emacs `buffer-file-truename` model) instead of calling `symlink_metadata` + `canonicalize` on every `buffer_info()` call.
  - Added O(1) zero-allocation `Kernel::buffer_editability(id)` and `Kernel::buffer_rev(id)` (additive kernel APIs; wired `can_coalesce_plain_char()`, `is_editable_text()`, and `sync_lsp_did_change()` to them — 0 syscalls, 0 heap allocations per keystroke).
  - Deduplicated `ui::render` to fetch `BufferInfo` once per frame instead of twice (`render_editor` + `render_status_bar`).
- **External mid-session symlink retarget detection (`dream-kernel`):** `save_buffer` verifies the live symlink target against the cached open-time target once on save, flagging `KernelError::DiskConflict` even if the retargeted destination happens to contain identical bytes.

## [0.3.2] - 2026-12-14

### Correctness, Performance & Security
- **Fixed `>16 MiB` unjournaled insert hole + zero-copy `1.0×` dirty-cap RSS (`dream-buffer` + `dream-kernel`):**
  - `PendingJournalEdit` now shares the exact `Arc<[u8]>` owned by `Piece::Mem` (eliminating the `~2.1×` RAM duplication before journal flush).
  - `flush_incremental_journal` streams SHA-256 + writes directly from `Arc<[u8]>` slices in `<=16 MiB` sequential `DRMJRN03` delta chunks — no edit of any size is ever silently dropped, and edits inside an unflushed `>16 MiB` insert replay in exact order.
  - Added dedicated `BufferError::DirtyMemoryLimitExceeded` / `KernelError::DirtyMemoryLimitExceeded` (code `16`) with atomic pre-mutation refusal (no partial paste state).
- **Recovered `1.14 ms` startup baseline (`dream-tui`):** Deferred reading `update-prefs` and spawning the background update check until after the first frame has rendered **and** the user has been idle for 500 ms (Emacs `run-with-idle-timer` model: `0 µs` startup cost, no hitch during active typing).
- **Hardened state & temp file writes (`dream-tui` + `dream-buffer`):** Upgraded `save_update_prefs` and `PagedFile::save_to_path` sibling temp files to `O_EXCL` (`create_new(true)` + `0o600` on Unix) + `sync_all` + atomic `rename`.
- **Scoped `--lsp` trust without blanket workspace trust (`dream-platform` + `dream-kernel` + `dream-tui`):** Added `Kernel::mint_explicit_command_token(ws, program)` / `TrustAuthority::mint_scoped` so `--lsp <program>` authorizes only that binary while leaving `is_workspace_trusted(ws) == false` (and still revoking immediately on `set_workspace_trusted(ws, false)` or `close_workspace(ws)`).
- **Symlink preservation & loud truename warning (`dream-buffer` + `dream-kernel` + `dream-tui`):** `PagedFile::save_to_path` now resolves symlinks before atomic rename (never silently forking a symlink into a detached regular file), `BufferInfo.symlink_target` surfaces the resolved target path, and `dream-tui` displays a prominent status-bar warning on open.

## [0.3.1] - 2026-12-13

### Security & Correctness
- **Fixed metadata-touch save trap on `>64 MiB` Piece-Table files (`dream-buffer` + `dream-kernel`):** `resolve_conflict(KeepInMemory)` now refreshes the backing handle's `opened_stat` (so `touch`/`chmod`/hardlink no longer traps unsaved edits), and `save_buffer_as` to a fresh path allows metadata-only changes whenever the backing byte length is intact (external truncation still aborts safely).
- **Hardened `--update` self-updater (`dream-tui`):**
  - Removed `GH_TOKEN`/`GITHUB_TOKEN` completely (zero token/argv/redirect leak surface) and switched latest-version discovery to the public `releases/latest` HTTPS redirect (no API rate limit).
  - Enforced strict SemVer `(major, minor, patch)` ordering to refuse downgrades.
  - Added `--proto-redir =https`, `--max-filesize` caps (1 MiB manifest, 64 MiB binary), and `O_EXCL` (`create_new`) temp-file creation streaming `curl` stdout directly into the file descriptor (closing symlink-follow clobber).
  - Added non-blocking background update notification (once per release, 0 startup latency) with full user control: in-app `[U]pdate now | [I]gnore <tag> | [D]isable checks | [Esc] later` banner (persisted in `update-prefs` so ignored releases never nag again), plus `--no-update-check`, `--disable-update-check`, `--enable-update-check`, and `DREAM_NO_UPDATE_CHECK=1`.
- **Fixed `~2×` dirty-cap RSS undercount (`dream-buffer`):** Capped `ByteEdit.inserted_bytes` event payload copies to 4 KiB on `PagedFile` edits so `KernelEvent::BufferEdited` never duplicates multi-MiB `Piece::Mem` allocations in RAM.
- **Crash-recovery `DRMJRN03` delta journaling for `>64 MiB` Piece-Table files (`dream-buffer` + `dream-kernel` + `dream-tui`):** Wired `flush_incremental_journal`, `scan_pending_recoveries`, and `Kernel::restore_recovery` for disk-backed `>64 MiB` / multi-GiB files — writes delta-sized `DRMJRN03` journals (`~310 B`), verifies the 128-bit `FastHash128` base fingerprint before replay (refusing if the backing file changed), and restores deltas directly onto a lazy `PagedFile` with zero OOM.
- **Honest `>64 MiB` status text (`dream-tui`):** Updated the `--lsp` skip message (`>64 MiB disk-paged file (snapshot disabled)`) and `F5` banner (`Piece-Table, 4 MiB LRU, DRMJRN03 recovery`).

## [0.3.0] - 2026-12-13

### Added & Performance
- **Self-updater (`dream-tui --update`):** Downloads the newest OS/arch release binary from GitHub Releases over HTTPS/TLS 1.2+, verifies its SHA-256 digest against `SHA256SUMS.txt`, and atomically replaces the running executable (Windows `.old` rename dance; zero extra crates).
- **128-bit `FastHash128` for `DiskFingerprint` + `DRMJRN03` (`dream-buffer`):** Added a zero-dependency, pure-Rust dual-seed XXH64 streaming hasher (`~10×` faster than software SHA-256) for accidental/concurrent disk-change detection, cutting 50 MB save CPU roughly in half while keeping SHA-256 for recovery snapshot & journal record integrity and preserving `DRMJRN01`/`DRMJRN02` backward compatibility.
- **Editable QEmacs-style Piece-Table `PagedFile` for all `>64 MiB` / multi-GiB files (`dream-buffer` + `dream-kernel` + `dream-tui`):**
  - Unified all `>64 MiB` files (100 MiB, 300 MiB, 500 MiB, 1 GiB+) onto the disk-backed lazy Piece-Table tier (`~3 ms` open at `~4 MB` RSS, hard **4 MiB LRU** read cache, **512 KiB** bounded line index).
  - **`F5` now unlocks OOM-safe editing at any file size (including 300 MiB / 1 GiB!):** edits split `Piece::Disk` into `[Disk, Mem, Disk]`; `Ctrl+A → Delete → Ctrl+Z` on 1 GiB stores a 24-byte `Piece::Disk` in undo history (0 extra RAM); total live + undo/redo `Piece::Mem` RAM is strictly capped at **256 MiB**.
  - **Atomic streaming save + rebase:** verifies `fstat` `(len, mtime, ctime)` before streaming, streams 64 KiB chunks (`1.0×` file writes) to a sibling temp file, materializes small (`<= 16 MiB` total) undo pieces (evicting giant ones per Emacs `undo-outer-limit`), closes the backing handle before `rename` (Windows-safe + frees old Unix inodes immediately), reopens, and rebases to a single fresh `Piece::Disk`.

## [0.2.5] - 2026-12-13

### Security & Correctness
- **Paged-tier external-change OOM bypass & staleness fix (`dream-buffer` + `dream-kernel`):** `check_disk_change` on disk-backed `>256 MiB` buffers now compares `(len, mtime, ctime)` and reopens a fresh `PagedFile` in O(1) time (~1 ms, 4 MiB LRU) instead of calling `std::fs::read` — closing the OOM/editability bypass and clearing stale cached pages on external modify/replace/truncate.
- **Paged-tier far jumps, bounded line index, & API guards (`dream-buffer` + `dream-kernel` + `dream-tui`):**
  - Capped `PagedFile` line checkpoints at 65,536 entries (~512 KiB max RAM via 2× dynamic stride thinning) so even 10 GiB files of 2-byte lines stay strictly bounded.
  - Unclamped `Ctrl+G` and `Kernel::read_lines` far jumps on paged files while preserving 1 ms open on 1 GiB single-line files (`ended_with_newline` short-circuit).
  - Refused `read_bytes` ranges `>16 MiB` (`KernelError::InvalidRange`) and recovery snapshots on file-backed buffers instead of silently truncating or writing empty snapshots.
  - Updated paged-file open and `--lsp` status messages to accurately report read-only disk-paged mode; `sync_lsp_did_change` only advances `last_lsp_rev` on `Ok(())`.
- **Save-hash `ctime` hardening (`dream-kernel`):** Added unrestorable Unix `ctime` (`ctime` + `ctime_nsec`) to pre-save `stat()` validation (and always stream-hashes on non-Unix), closing same-length + `utimens` mtime-restoration clobber attacks on sub-second local filesystems (coarse-timestamp network mounts remain a known boundary).
- **Journal `O_NOFOLLOW` & relative-path protection (`dream-platform` + `dream-buffer` + `dream-tui`):** Opened `.dream-journal` appends via `open_append_nofollow` (`O_NOFOLLOW` on Unix), absolutized/canonicalized file paths on open in `dream-tui`, and prevented orphan cleanup from deleting journals with relative `original_path`s.
- **Kernel-level parent-directory TOCTOU guard & linkdir truename warnings (`dream-kernel` + `dream-tui`):** Moved parent-directory symlink-swap refusal directly into `Kernel::save_buffer` for all embedders, and resolved/warned on symlinked ancestor directories (`linkdir/file` and CLI `linkdir`) on open.

## [0.2.4] - 2026-12-13

### Fixed & Added
- **Disk-backed lazy paged tier for `>256 MiB` files (`dream-buffer` + `dream-kernel` + `dream-tui`):** Replaced the 256 MiB hard refusal with a QEmacs-style disk-backed `PagedFile` using positional `read_at` (`pread`/`seek_read`) and a hard **4 MiB LRU page cache** (`64 × 64 KiB` pages), opening 300 MiB+ regular files in ~1 ms with constant memory, lazy sparse line indexing, streaming search, and OOM-safe read-only enforcement (special files like `/dev/zero`/FIFOs remain rejected).
- **Terminal EOF / PTY hangup exit (`dream-tui`):** Treated `crossterm::event::poll`/`read` errors and Unix `POLLHUP`/`POLLERR` (via safe `rustix::event::poll`) as clean hangup exits (Emacs `tty_eof` behavior), restoring the terminal and flushing crash recovery in ~1 ms instead of spinning at 100% CPU.
- **Live LSP `textDocument/didChange` & `--lsp-arg` (`comp-lsp` + `dream-tui`):** Added `LspClient::did_change_full`, wired live `didChange` notifications on edits/undo/redo/reload (and `didClose`/`didOpen` on Explorer file switches), added repeatable `--lsp-arg <ARG>` without shell expansion, and documented `--lsp` workspace trust in `--help`.
- **Clean feature builds (`dream-kernel`):** Gated optional `dream-platform` behind the `workspace` feature and moved `serde_json` to `[dev-dependencies]`, eliminating unused-dependency warnings under `--features core`.

## [0.2.3] - 2026-12-13

### Fixed & Added
- **Compact binary recovery journal (`DRMJRN02`) + compaction + orphan cleanup (`dream-buffer`):** Replaced JSON `Vec<u8>` byte-array delta encoding (~4× inflation) with compact binary records (`1.0×` raw byte size), added automatic compaction to `DRMRCV01` when a journal grows past `max(256 KiB, 2 × file_size)` on `<= 8 MiB` buffers, and cleaned up orphaned `.dream-journal` files when their base file is deleted or externally modified.
- **Proactive idle-server revocation & streaming diagnostic parser (`comp-lsp`):**
  - Added a 50 ms `TrustStatus` watchdog in the writer thread so revoking workspace trust immediately kills even an idle language server without waiting for the next outbound call.
  - Stream-deserialized `textDocument/publishDiagnostics` directly into a bounded `10,000`-item `Vec` (skipping excess items with `serde::de::IgnoredAny` without allocating a `serde_json::Value` DOM), cutting 100k-diagnostic flood RSS spikes dramatically.
- **TUI `>64 MiB` opt-in (`F5`), dirty New File prompt-first, & `--lsp` wiring (`dream-kernel` + `dream-tui`):**
  - Exposed `Kernel::allow_large_file_editing(id)` and bound `F5` in `dream-tui` to opt into editing `>64 MiB` `LargeFileReadOnly` files.
  - Prompted *before* touching disk when pressing `n` (New File) in the Explorer with an unsaved buffer (`ConfirmCreateNewFile`).
  - Wired `comp-lsp` (`LspComponent`) into `dream-tui` with `--lsp <program>`, `did_save` notifications, `kernel.pump_inbox()` in the event loop, and live `E:<n> W:<n>` diagnostic counts in the status bar.

## [0.2.2] - 2026-12-12

### Performance & Reliability
- **Single-pass save hashing (`dream-buffer` + `dream-kernel`):** Fused SHA-256 fingerprinting into `atomic_write_chunks` (eliminating the second full-rope hash pass) and skipped redundant pre-save `DiskFingerprint::from_path` hashing when `stat()` `(len, mtime)` is unchanged and settled, cutting large-file save CPU by >2×.
- **`comp-lsp` flood & lifecycle hardening:**
  - Pre-indexed `LineOffsetIndex` + pre-parse `10,000` diagnostic/token cap eliminates quadratic O(D × N) diagnostic floods.
  - Added read-only `TrustStatus` live revocation check on every outbound LSP call (immediately terminating the running server if workspace trust is revoked).
  - Flushed `shutdown` + `exit` through the writer thread before child teardown in `Drop`.
  - Drained oversized `>16 MiB` frames cleanly without killing the reader thread.

## [0.2.1] - 2026-12-12

### Fixed
- **Recovery journal after `KeepInMemory` conflict:** Updating `disk_fingerprint` on a dirty buffer now forces full-snapshot fallback (`DRMRCV01`) and clears any stale delta journal until the next clean save, preventing wrong-base delta replay.
- **Consistent 64 MiB UTF-8 editability:** `detect_charset_and_editability` now stream-validates UTF-8 up to 64 MiB, preventing `>2 MiB` files from dropping to `LargeFileReadOnly` on external disk reload or crash recovery.
- **`comp-lsp` real-server lifecycle & resilience:** Captures the server's `semanticTokensProvider.legend.tokenTypes` and sends `initialized` on `initialize` response, replies `result: null` to server→client requests (`workspace/configuration`, etc.), sends `shutdown`/`exit` on drop, drops stale `publishDiagnostics` by `params.version`, survives malformed JSON frames with bounded 8 KiB header lines, and clamps mid-surrogate UTF-16 columns to the character start boundary.

## [0.2.0] - 2026-12-12

### Added
- **Input coalescing (`dream-tui`):** Bounded event batching (up to 128 events / 8 ms per frame) plus plain-character run coalescing into single atomic rope edits before redrawing.
- **Incremental crash-recovery journal (`DRMJRN01`):** Append-only, per-record SHA-256 checksummed delta journal (`flush_incremental_journal`) writing bytes instead of megabytes on large files, with clean truncated-tail crash replay.
- **64 MiB streaming editable files:** Files between 2 MiB and 64 MiB now stream-validate UTF-8 directly over 4 KiB `ByteRope` leaves (zero full-file allocation) and open directly as `EditableText`.
- **`comp-lsp` component crate:** Pure-Rust, `#![forbid(unsafe_code)]`, zero-`cc` background LSP client (`DreamComponent`) with `TrustToken`-gated spawning, `Content-Length` JSON-RPC framing, UTF-16 surrogate-pair mapping, and off-thread delivery of diagnostics + semantic tokens into `KernelInbox::SetDecorations`.

## [0.1.6] - 2026-12-12

### Fixed
- **TUI Find mode:** Pressing `Enter` inside `Ctrl+F` Find now stays in Find mode and steps through matches instead of exiting and inserting newlines into the buffer (`Esc` closes Find cleanly).
- **Kernel workspace-edit rollback:** `apply_workspace_edit` now snapshots and restores buffer decorations verbatim on rollback, preserving overlapping and fully swallowed decoration spans with 100% fidelity.
- **Cross-platform builds:** Silenced a Windows-only unused-variable test warning and gated `dream-buffer`'s `dream-platform` / `serde_json` dependencies to non-`wasm32` targets.

## [0.1.5] - 2026-12-12

### Security & Hardening
- **Recovery snapshot hardening:** Enforced owner-only (`0600`) snapshot permissions on Unix, verified `rec-<sha256(doc_id)>.dream-recovery` filenames, strictly bound recovery matching to canonical `original_path` (closing cross-path redirect attacks), displayed `original_path` in the recovery banner, and switched the 128 MiB aggregate scan cap to `continue` so large files cannot starve genuine snapshots.
- **Parent-directory TOCTOU guard:** Recorded each opened buffer's canonical parent directory and refused `Ctrl+S` if the parent directory changed or became a symlink.
- **Symlink visibility (`dired`-style):** `Kernel::list_directory` classifies all symlinks (including symlinks-to-directories) as `FsEntryKind::Symlink` (`@` marker in Explorer), and opening a symlink resolving outside the workspace notes `(outside workspace)`.
- **Clean `Ctrl+S` no-op & eager `TrustAuthority`:** `Ctrl+S` on an unmodified buffer is a zero-I/O no-op (`"No changes need to be saved"`), and `Kernel::new()` claims `TrustAuthority` eagerly at startup.

## [0.1.4] - 2026-12-12

### Added & Fixed
- **Epoch-stamped `TrustToken` revocation:** Replaced boolean trust flags with monotonic `AtomicU64` trust epochs so revoking and re-trusting a workspace never resurrects previously minted tokens.
- **Symlink truename open:** Opening a symlink resolves to its canonical target (Emacs `find-file-visit-truename` behavior) so legitimate symlinked files save cleanly while keeping write-time symlink swap refusal intact.
- **Stateful split-delivery CRLF coalescing:** Coalesces `\r` + `\n` across separate PTY read batches into a single newline.
- **Decoration rollback/reload & `file_id` refresh:** Cleared stale decorations on disk reload and refreshed Unix `(dev, ino)` file identity on rename/reload.

## [0.1.3] - 2026-12-12

### Added & Fixed
- **Streaming pre-save fingerprint:** Replaced full-file `fs::read` with 64 KiB streaming `DiskFingerprint::from_path`, cutting 100 MB save peak RSS from ~206 MB back to ~101.5 MB.
- **Emacs-grade buffer & kernel invariants:** Strict range validation (`BufferError::InvalidRange`), O(replacement) zero-flatten no-op edits, decoration tracking across edits/undo/redo, hardlink alias detection (`open_aliases` + `(dev, ino)` save conflict flagging), cross-component hijack protection, panic-safe component lifecycle (`catch_unwind` rollback), and `KernelInbox` sender/request validation.
- **TUI hardening:** Workspace-confined Save-As + TOCTOU symlink refusal, honest `(64+ items)` / `(1000+ items)` recursive delete counts, `SIGQUIT` terminal restore + recovery flush, and Windows racy-mtime guard in `check_disk_change`.

## [0.1.2] - 2026-12-12

### Added & Fixed
- **Core safety:** Enforced `Editability::EditableText` in `commit_transaction`, prevented `replace_raw_bytes` + `undo` corruption, added 128 MiB recovery scan cap and symlinked recovery-dir rejection, and added same-path sibling `DiskConflict` detection.
- **TUI polish:** Added Unix `SIGTERM`/`SIGINT`/`SIGHUP` clean terminal restore, canonicalized Explorer symlink confinement, `Ctrl+J` newline support, UTF-8 BOM cursor floor, Explorer rename/delete open-buffer path sync, and true 2-second post-edit recovery debounce.
- Added Dream logo to `assets/` and `README.md`.

## [0.1.1] - 2026-12-11

### Added & Fixed
- **Zero-copy streaming search:** Added `ByteRope::find_bytes` (~6× faster than Vim at 100 MB with ~0 MB retained RSS).
- **Zero-CVE pure-Rust dependency tree:** Upgraded `ratatui 0.30.2` / `lru 0.18.5` (0 OSV advisories, 0 `cc` build dependencies, `#![forbid(unsafe_code)]`).
- **TUI security & usability:** Added terminal escape-sequence sanitization, strict Ctrl/Alt modifier guards, bracketed paste atomicity, `/dev/zero`/FIFO rejection + 256 MiB cap, and signed cross-platform release binaries (Sigstore/SLSA provenance).

## [0.1.0] - 2026-12-11

### Added
- Initial release of Dream's 4-crate pure-Rust workspace:
  - `dream-platform`: Cross-OS paths/URIs, atomic chunked writes, shared positional reads, `TrustAuthority`/`TrustToken`, and `wasm32` `PlatformFs`.
  - `dream-buffer`: 4 KiB-paged Copy-on-Write B-tree (`ByteRope`), O(1) snapshots, O(log N) edits & UTF-8/UTF-16 line indexing, lossless `LF`/`CRLF`/`Mixed` patching, undo/redo tree, and checksummed crash-recovery snapshots.
  - `dream-kernel`: In-process FFI-ready editor microkernel (`core`, `workspace`, `extensibility` features) with generational handles, multi-workspace trust, atomic cross-file edits, `KernelInbox`, decorations, and `ServiceRegistry`.
  - `dream-tui`: Cross-platform terminal editor (`ratatui` + `crossterm`) with Folder Explorer, Text/Hex views, QEmacs-style bindings, Help overlay, external disk-change conflict prompts, and crash-recovery prompts.
